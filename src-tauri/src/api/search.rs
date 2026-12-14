//! QQ 音乐桌面端全局搜索（单曲 / 歌单 / 专辑 / 歌手）与热搜关键词。

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::api::client::QqMusicClient;
use crate::api::cover::{album_cover_url, proxied_cover_url, singer_cover_url};
use crate::api::credential::Credential;
use crate::api::media::parse_qq_song;
use crate::api::recommend::OnlinePlaylistCard;
use crate::core::state::TrackSummary;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SearchKind {
    Song,
    Playlist,
    Album,
    Singer,
}

impl SearchKind {
    fn qq_search_type(self) -> u8 {
        match self {
            Self::Song => 0,
            Self::Singer => 1,
            Self::Album => 2,
            Self::Playlist => 3,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumCardSummary {
    pub mid: String,
    pub name: String,
    pub artist: String,
    pub publish_time: String,
    pub cover_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SingerCardSummary {
    pub mid: String,
    pub name: String,
    pub song_count: u64,
    pub album_count: u64,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchPageResult {
    pub query: String,
    pub kind: SearchKind,
    pub page: u32,
    pub total: u64,
    pub has_more: bool,
    pub songs: Vec<TrackSummary>,
    pub playlists: Vec<OnlinePlaylistCard>,
    pub albums: Vec<AlbumCardSummary>,
    pub singers: Vec<SingerCardSummary>,
}

pub async fn search_desktop(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    query: &str,
    kind: SearchKind,
    page: u32,
    page_size: u32,
    liked_mids: &HashSet<String>,
) -> Result<SearchPageResult, String> {
    let trimmed = query.trim();
    let page = page.max(1);
    let page_size = page_size.clamp(10, 50);

    if trimmed.is_empty() {
        return Ok(SearchPageResult {
            query: String::new(),
            kind,
            page,
            total: 0,
            has_more: false,
            songs: Vec::new(),
            playlists: Vec::new(),
            albums: Vec::new(),
            singers: Vec::new(),
        });
    }

    let primary_type = kind.qq_search_type();
    let first_res = execute_desktop_search_once(
        api_client,
        credential,
        trimmed,
        kind,
        primary_type,
        page,
        page_size,
        liked_mids,
    )
    .await;

    // 歌手分类在部分客户端协议下映射到 search_type=9；若 search_type=1 返回空列表则无缝回退试一次 9
    if kind == SearchKind::Singer {
        match first_res {
            Ok(res) if !res.singers.is_empty() => return Ok(res),
            Ok(empty_res) => {
                if let Ok(alt) = execute_desktop_search_once(
                    api_client,
                    credential,
                    trimmed,
                    kind,
                    9,
                    page,
                    page_size,
                    liked_mids,
                )
                .await
                {
                    if !alt.singers.is_empty() {
                        return Ok(alt);
                    }
                }
                return Ok(empty_res);
            }
            Err(err) => {
                if let Ok(alt) = execute_desktop_search_once(
                    api_client,
                    credential,
                    trimmed,
                    kind,
                    9,
                    page,
                    page_size,
                    liked_mids,
                )
                .await
                {
                    return Ok(alt);
                }
                return Err(err);
            }
        }
    }

    first_res
}

#[allow(clippy::too_many_arguments)]
async fn execute_desktop_search_once(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    trimmed_query: &str,
    kind: SearchKind,
    search_type: u8,
    page: u32,
    page_size: u32,
    liked_mids: &HashSet<String>,
) -> Result<SearchPageResult, String> {
    let search_id = generate_search_id(page);

    let payload = json!({
        "comm": api_client.build_auth_comm(credential),
        "req_0": {
            "module": "music.search.SearchCgiService",
            "method": "DoSearchForQQMusicDesktop",
            "param": {
                "remoteplace": "txt.yqq.center",
                "searchid": search_id,
                "query": trimmed_query,
                "search_type": search_type,
                "num_per_page": page_size,
                "page_num": page,
                "grp": 1
            }
        }
    });

    let raw = api_client.post_musicu_u6(&payload, credential).await?;
    let top_code = raw.json.get("code").and_then(Value::as_i64).unwrap_or(-1);
    let req_code = raw
        .json
        .pointer("/req_0/code")
        .and_then(Value::as_i64)
        .unwrap_or(-1);

    if top_code != 0 || req_code != 0 {
        eprintln!(
            "[api/search] query={trimmed_query:?} type={search_type} http={} top_code={top_code} req_code={req_code} count=0",
            raw.http_status
        );
        return Err(format!(
            "搜索接口返回异常（code={}），请稍后重试",
            if req_code != 0 { req_code } else { top_code }
        ));
    }

    let data = raw
        .json
        .pointer("/req_0/data")
        .ok_or_else(|| "搜索服务返回数据为空".to_string())?;

    let result = parse_search_data(data, trimmed_query, kind, page, page_size, liked_mids);
    let count = match kind {
        SearchKind::Song => result.songs.len(),
        SearchKind::Playlist => result.playlists.len(),
        SearchKind::Album => result.albums.len(),
        SearchKind::Singer => result.singers.len(),
    };
    eprintln!(
        "[api/search] query={trimmed_query:?} type={search_type} top_code={top_code} req_code={req_code} total={} count={count}",
        result.total
    );

    Ok(result)
}

fn parse_search_data(
    data: &Value,
    trimmed_query: &str,
    kind: SearchKind,
    page: u32,
    page_size: u32,
    liked_mids: &HashSet<String>,
) -> SearchPageResult {
    let total = data
        .pointer("/meta/sum")
        .or_else(|| data.pointer("/meta/estimate_sum"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let mut songs = Vec::new();
    let mut playlists = Vec::new();
    let mut albums = Vec::new();
    let mut singers = Vec::new();

    match kind {
        SearchKind::Song => {
            if let Some(list) = data.pointer("/body/song/list").and_then(Value::as_array) {
                for item in list {
                    if let Some(track) = parse_qq_song(item, liked_mids) {
                        songs.push(track);
                    }
                }
            }
        }
        SearchKind::Playlist => {
            if let Some(list) = data.pointer("/body/songlist/list").and_then(Value::as_array) {
                for item in list {
                    let Some(id) = item
                        .get("dissid")
                        .or_else(|| item.get("tid"))
                        .and_then(|v| {
                            v.as_str()
                                .map(ToString::to_string)
                                .or_else(|| v.as_u64().map(|n| n.to_string()))
                        })
                        .filter(|s| !s.is_empty() && s != "0")
                    else {
                        continue;
                    };
                    let title = strip_highlight_tags(
                        item.get("dissname")
                            .or_else(|| item.get("title"))
                            .and_then(Value::as_str)
                            .unwrap_or("未命名歌单"),
                    );
                    let creator = strip_highlight_tags(
                        item.pointer("/creator/name")
                            .or_else(|| item.get("creator_name"))
                            .and_then(Value::as_str)
                            .unwrap_or("音乐达人"),
                    );
                    let cover_url = item
                        .get("imgurl")
                        .or_else(|| item.get("logo"))
                        .and_then(Value::as_str)
                        .and_then(proxied_cover_url);
                    let song_count = item
                        .get("song_count")
                        .or_else(|| item.get("songnum"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    let listen_num = item
                        .get("listennum")
                        .or_else(|| item.get("listen_num"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    playlists.push(OnlinePlaylistCard {
                        id,
                        title,
                        subtitle: creator,
                        cover_url,
                        listen_num,
                        song_count,
                    });
                }
            }
        }
        SearchKind::Album => {
            if let Some(list) = data.pointer("/body/album/list").and_then(Value::as_array) {
                for item in list {
                    let Some(mid) = item
                        .get("albumMID")
                        .or_else(|| item.get("albumMid"))
                        .or_else(|| item.get("album_mid"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let name = strip_highlight_tags(
                        item.get("albumName")
                            .or_else(|| item.get("album_name"))
                            .and_then(Value::as_str)
                            .unwrap_or("未知专辑"),
                    );
                    let artist = strip_highlight_tags(
                        item.get("singerName")
                            .or_else(|| item.get("singer_name"))
                            .and_then(Value::as_str)
                            .unwrap_or("未知歌手"),
                    );
                    let publish_time = item
                        .get("publicTime")
                        .or_else(|| item.get("publishDate"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    albums.push(AlbumCardSummary {
                        mid: mid.to_string(),
                        name,
                        artist,
                        publish_time,
                        cover_url: album_cover_url(mid, 300),
                    });
                }
            }
        }
        SearchKind::Singer => {
            let singer_arr = data
                .pointer("/body/singer/list")
                .or_else(|| data.pointer("/body/zhida/list"))
                .and_then(Value::as_array);
            if let Some(list) = singer_arr {
                for item in list {
                    let Some(mid) = item
                        .get("singerMID")
                        .or_else(|| item.get("singerMid"))
                        .or_else(|| item.get("singer_mid"))
                        .or_else(|| item.pointer("/custom_info/singer_mid"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let name = strip_highlight_tags(
                        item.get("singerName")
                            .or_else(|| item.get("singer_name"))
                            .or_else(|| item.get("title"))
                            .and_then(Value::as_str)
                            .unwrap_or("未知歌手"),
                    );
                    let song_count = item
                        .get("songNum")
                        .or_else(|| item.get("song_num"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let album_count = item
                        .get("albumNum")
                        .or_else(|| item.get("album_num"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let avatar_url = item
                        .get("singerPic")
                        .or_else(|| item.get("pic"))
                        .and_then(Value::as_str)
                        .and_then(proxied_cover_url)
                        .or_else(|| singer_cover_url(mid, 300));
                    singers.push(SingerCardSummary {
                        mid: mid.to_string(),
                        name,
                        song_count,
                        album_count,
                        avatar_url,
                    });
                }
            }
        }
    }

    let current_len = match kind {
        SearchKind::Song => songs.len(),
        SearchKind::Playlist => playlists.len(),
        SearchKind::Album => albums.len(),
        SearchKind::Singer => singers.len(),
    };
    let fetched_so_far =
        u64::from(page.saturating_sub(1)) * u64::from(page_size) + current_len as u64;
    let has_more = current_len >= page_size as usize && (total == 0 || fetched_so_far < total);

    SearchPageResult {
        query: trimmed_query.to_string(),
        kind,
        page,
        total,
        has_more,
        songs,
        playlists,
        albums,
        singers,
    }
}

fn generate_search_id(page: u32) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(1_700_000_000_000);
    format!("{}{:04}", millis, page % 10000)
}

fn strip_highlight_tags(raw: &str) -> String {
    raw.replace("<em>", "")
        .replace("</em>", "")
        .replace("&amp;", "&")
        .trim()
        .to_string()
}

/// 获取官方热门搜索关键词（接口失败时回退清爽内置词）
pub async fn fetch_hot_search_keys(api_client: &QqMusicClient) -> Vec<String> {
    let payload = json!({
        "comm": api_client.build_auth_comm(None),
        "hot": {
            "module": "music.musicsearch.HotkeyService",
            "method": "GetHotkeyForQQMusicMobile",
            "param": {
                "remoteplace": "txt.mqq.all",
                "searchid": "1"
            }
        }
    });

    if let Ok(raw) = api_client.post_musicu_u6(&payload, None).await {
        if let Some(arr) = raw
            .json
            .pointer("/hot/data/vec_hotkey")
            .and_then(Value::as_array)
        {
            let keys: Vec<String> = arr
                .iter()
                .filter_map(|item| item.get("query").and_then(Value::as_str))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .take(10)
                .collect();
            if !keys.is_empty() {
                return keys;
            }
        }
    }

    vec![
        "周杰伦".to_string(),
        "林俊杰".to_string(),
        "陈奕迅".to_string(),
        "邓紫棋".to_string(),
        "陶喆".to_string(),
        "方大同".to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_four_desktop_search_categories() {
        let liked = HashSet::new();

        let song_data = json!({
            "meta": { "sum": 120 },
            "body": {
                "song": {
                    "list": [{
                        "id": 97773,
                        "mid": "0039MnYb0qxYhV",
                        "name": "晴天",
                        "interval": 269,
                        "singer": [{ "mid": "0025NhlN2yWrP4", "name": "周杰伦" }],
                        "album": { "mid": "000MkMni19ClKG", "name": "叶惠美" }
                    }]
                }
            }
        });
        let r_song = parse_search_data(&song_data, "晴天", SearchKind::Song, 1, 30, &liked);
        assert_eq!(r_song.total, 120);
        assert_eq!(r_song.songs.len(), 1);
        assert_eq!(r_song.songs[0].title, "晴天");

        let pl_data = json!({
            "meta": { "sum": 5 },
            "body": {
                "songlist": {
                    "list": [{
                        "dissid": "90283746",
                        "dissname": "<em>我不难过</em> 深夜单曲",
                        "creator": { "name": "听歌人" },
                        "song_count": 42,
                        "listennum": 12345
                    }]
                }
            }
        });
        let r_pl = parse_search_data(&pl_data, "我不难过", SearchKind::Playlist, 1, 30, &liked);
        assert_eq!(r_pl.playlists.len(), 1);
        assert_eq!(r_pl.playlists[0].title, "我不难过 深夜单曲");

        let album_data = json!({
            "meta": { "sum": 3 },
            "body": {
                "album": {
                    "list": [{
                        "albumMID": "000MkMni19ClKG",
                        "albumName": "叶惠美",
                        "singerName": "周杰伦",
                        "publicTime": "2003-07-31"
                    }]
                }
            }
        });
        let r_alb = parse_search_data(&album_data, "叶惠美", SearchKind::Album, 1, 30, &liked);
        assert_eq!(r_alb.albums.len(), 1);
        assert_eq!(r_alb.albums[0].mid, "000MkMni19ClKG");

        let singer_data = json!({
            "meta": { "sum": 2 },
            "body": {
                "singer": {
                    "list": [{
                        "singerMID": "0025NhlN2yWrP4",
                        "singerName": "<em>周杰伦</em>",
                        "songNum": 520,
                        "albumNum": 36
                    }]
                }
            }
        });
        let r_sgr = parse_search_data(&singer_data, "周杰伦", SearchKind::Singer, 1, 30, &liked);
        assert_eq!(r_sgr.singers.len(), 1);
        assert_eq!(r_sgr.singers[0].name, "周杰伦");
    }
}
