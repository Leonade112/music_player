//! 个人在线曲库（我喜欢、自建与收藏歌单）、歌单/专辑/歌手详情、新建歌单与歌单增删曲目同步。

use std::collections::HashSet;
use std::fmt;
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};

use crate::api::client::{is_auth_expired_code, QqMusicClient};
use crate::api::cover::{album_cover_url, proxied_cover_url, singer_cover_url};
use crate::api::credential::{Credential, LoginType};
use crate::api::media::parse_qq_song;
use crate::api::sign::hash33;
use crate::core::state::{PlaylistSummary, TrackSummary};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedSongIdentity {
    pub song_id: u64,
    pub song_type: u64,
    pub resolved_via_track_info: bool,
}

#[derive(Debug, Clone)]
pub struct PlaylistWriteError {
    pub code: Option<i64>,
    pub message: String,
    pub auth_expired: bool,
}

impl fmt::Display for PlaylistWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserLibrarySyncData {
    pub favorites_disstid: Option<String>,
    pub favorites_count: usize,
    pub favorites_tracks: Vec<TrackSummary>,
    pub created_playlists: Vec<PlaylistSummary>,
    pub collected_playlists: Vec<PlaylistSummary>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistDetailData {
    pub id: String,
    pub title: String,
    pub description: String,
    pub creator: String,
    pub cover_url: Option<String>,
    pub total_count: usize,
    pub tracks: Vec<TrackSummary>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumDetailData {
    pub mid: String,
    pub name: String,
    pub artist: String,
    pub singer_mid: Option<String>,
    pub publish_time: String,
    pub company: String,
    pub description: String,
    pub cover_url: Option<String>,
    pub tracks: Vec<TrackSummary>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SingerDetailData {
    pub mid: String,
    pub name: String,
    pub description: String,
    pub avatar_url: Option<String>,
    pub total_songs: u64,
    pub tracks: Vec<TrackSummary>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedPlaylistInfo {
    pub dir_id: Option<i64>,
    pub playlist_id: Option<String>,
    pub name: String,
}

/// 判断官方自建歌单条目是否为应在侧边栏展示的有效用户自建歌单
/// - 排除 `dirid == 201`（我喜欢，单独归类）
/// - 排除 `dir_show == 0`（隐藏/未展示系统目录）
/// - 排除系统保留目录（如 202 默认试听 / 205 QZone 背景音乐 / 206 历史占位）与空名/无效 `tid`
pub fn is_visible_created_playlist(
    dirid: i64,
    dir_show: Option<i64>,
    tid: &str,
    name: &str,
) -> bool {
    if dirid == 201 || matches!(dirid, 202 | 205 | 206) {
        return false;
    }
    if dir_show == Some(0) {
        return false;
    }
    let clean_tid = tid.trim();
    if clean_tid.is_empty() || clean_tid == "0" {
        return false;
    }
    let clean_name = name.trim();
    !(clean_name.is_empty() || clean_name == "QZone背景音乐")
}

/// 同步当前登录账号的“我喜欢”、自建歌单与收藏歌单
pub async fn fetch_user_library(
    api_client: &QqMusicClient,
    credential: &Credential,
) -> Result<UserLibrarySyncData, String> {
    let uin = credential.effective_uin_string();
    let numeric_uin = if credential.musicid > 0 {
        credential.musicid
    } else {
        uin.parse::<u64>().unwrap_or(0)
    };

    let created_url = format!(
        "https://c.y.qq.com/rsc/fcgi-bin/fcg_user_created_diss?hostuin={uin}&sin=0&size=200&g_tk=5381&format=json&inCharset=utf8&outCharset=utf-8"
    );
    let fav_url = format!(
        "https://c.y.qq.com/fav/fcgi-bin/fcg_get_profile_order_asset.fcg?uin={uin}&cid=205360956&userid={uin}&reqtype=3&sin=0&ein=200&format=json"
    );

    let (created_res, fav_res) = tokio::join!(
        api_client.get_json_with_cred(&created_url, Some(credential)),
        api_client.get_json_with_cred(&fav_url, Some(credential))
    );

    let mut favorites_disstid: Option<String> = None;
    let mut favorites_count: usize = 0;
    let mut created_playlists = Vec::new();
    let mut collected_playlists = Vec::new();

    if let Ok(created_json) = created_res {
        if let Some(list) = created_json
            .pointer("/data/disslist")
            .and_then(Value::as_array)
        {
            for item in list {
                let dirid = item.get("dirid").and_then(Value::as_i64).unwrap_or(0);
                let dir_show = item.get("dir_show").and_then(Value::as_i64);
                let tid = item
                    .get("tid")
                    .and_then(|v| {
                        v.as_u64()
                            .map(|n| n.to_string())
                            .or_else(|| v.as_str().map(ToString::to_string))
                    })
                    .unwrap_or_default();
                let name = item
                    .get("diss_name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let song_cnt = item
                    .get("song_cnt")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                let cover_url = item
                    .get("diss_cover")
                    .and_then(Value::as_str)
                    .and_then(proxied_cover_url);

                if dirid == 201 {
                    if !tid.is_empty() && tid != "0" {
                        favorites_disstid = Some(tid);
                        favorites_count = song_cnt;
                    }
                    continue;
                }

                if !is_visible_created_playlist(dirid, dir_show, &tid, &name) {
                    continue;
                }

                created_playlists.push(PlaylistSummary {
                    id: tid,
                    dir_id: if dirid > 0 { Some(dirid) } else { None },
                    name,
                    description: format!("{song_cnt} 首歌曲"),
                    track_ids: Vec::new(),
                    cover_accent: "#28b779".to_string(),
                    cover_url,
                    track_count: song_cnt,
                    is_online: true,
                    is_collected: false,
                    is_favorites_dir: false,
                });
            }
        }
    }

    // 若传统接口未返回自建歌单，回退尝试 musicu.fcg PlaylistBaseRead
    if favorites_disstid.is_none() && created_playlists.is_empty() && numeric_uin > 0 {
        let fallback_payload = json!({
            "comm": api_client.build_auth_comm(Some(credential)),
            "req": {
                "module": "music.musicasset.PlaylistBaseRead",
                "method": "GetPlaylistByUin",
                "param": {
                    "uin": numeric_uin
                }
            }
        });
        if let Ok(resp) = api_client.post_musicu(&fallback_payload, Some(credential)).await {
            if let Some(list) = resp
                .pointer("/req/data/v_playlist")
                .and_then(Value::as_array)
            {
                for item in list {
                    let dirid = item.get("dirId").and_then(Value::as_i64).unwrap_or(0);
                    let dir_show = item
                        .get("dirShow")
                        .or_else(|| item.get("dir_show"))
                        .and_then(Value::as_i64);
                    let tid = item
                        .get("tid")
                        .and_then(|v| {
                            v.as_u64()
                                .map(|n| n.to_string())
                                .or_else(|| v.as_str().map(ToString::to_string))
                        })
                        .unwrap_or_default();
                    let name = item
                        .get("dirName")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let song_cnt = item
                        .get("songNum")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    let cover_url = item
                        .get("picUrl")
                        .and_then(Value::as_str)
                        .and_then(proxied_cover_url);

                    if dirid == 201 && !tid.is_empty() && tid != "0" {
                        favorites_disstid = Some(tid);
                        favorites_count = song_cnt;
                    } else if is_visible_created_playlist(dirid, dir_show, &tid, &name) {
                        created_playlists.push(PlaylistSummary {
                            id: tid,
                            dir_id: if dirid > 0 { Some(dirid) } else { None },
                            name,
                            description: format!("{song_cnt} 首歌曲"),
                            track_ids: Vec::new(),
                            cover_accent: "#28b779".to_string(),
                            cover_url,
                            track_count: song_cnt,
                            is_online: true,
                            is_collected: false,
                            is_favorites_dir: false,
                        });
                    }
                }
            }
        }
    }

    if let Ok(fav_json) = fav_res {
        if let Some(list) = fav_json
            .pointer("/data/cdlist")
            .and_then(Value::as_array)
        {
            for item in list {
                let tid = item
                    .get("dissid")
                    .and_then(|v| {
                        v.as_u64()
                            .map(|n| n.to_string())
                            .or_else(|| v.as_str().map(ToString::to_string))
                    })
                    .unwrap_or_default();
                let name = item
                    .get("dissname")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if tid.is_empty() || tid == "0" || name.is_empty() {
                    continue;
                }
                let song_cnt = item
                    .get("songnum")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                let cover_url = item
                    .get("logo")
                    .and_then(Value::as_str)
                    .and_then(proxied_cover_url);

                collected_playlists.push(PlaylistSummary {
                    id: tid,
                    dir_id: None,
                    name,
                    description: format!("{song_cnt} 首歌曲"),
                    track_ids: Vec::new(),
                    cover_accent: "#3b76a8".to_string(),
                    cover_url,
                    track_count: song_cnt,
                    is_online: true,
                    is_collected: true,
                    is_favorites_dir: false,
                });
            }
        }
    }

    // 拉取“我喜欢”完整曲目列表（自动分页，支持数千首长歌单）
    let mut favorites_tracks = Vec::new();
    if let Some(ref fav_tid) = favorites_disstid {
        if let Ok(tid_num) = fav_tid.parse::<u64>() {
            if let Ok(detail) =
                fetch_playlist_detail(api_client, Some(credential), tid_num, &HashSet::new()).await
            {
                favorites_tracks = detail
                    .tracks
                    .into_iter()
                    .map(|mut t| {
                        t.liked = true;
                        t
                    })
                    .collect();
                favorites_count = favorites_tracks.len().max(favorites_count);
            }
        }
    }

    Ok(UserLibrarySyncData {
        favorites_disstid,
        favorites_count,
        favorites_tracks,
        created_playlists,
        collected_playlists,
    })
}

/// 获取歌单详情与完整曲目列表（自动按每页 500 首分页拉取，最高支持 5000 首长歌单）
pub async fn fetch_playlist_detail(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    disstid: u64,
    liked_mids: &HashSet<String>,
) -> Result<PlaylistDetailData, String> {
    const PAGE_SIZE: usize = 500;
    const MAX_SONGS: usize = 5000;

    let mut title = "歌单详情".to_string();
    let mut description = String::new();
    let mut creator = String::new();
    let mut cover_url: Option<String> = None;
    let mut total_count = 0usize;
    let mut tracks = Vec::new();
    let mut seen_ids = HashSet::new();

    let mut begin = 0usize;
    while begin < MAX_SONGS {
        let payload = json!({
            "comm": api_client.build_auth_comm(credential),
            "req_0": {
                "module": "music.srfDissInfo.aiDissInfo",
                "method": "uniform_get_Dissinfo",
                "param": {
                    "disstid": disstid,
                    "userinfo": if begin == 0 { 1 } else { 0 },
                    "tag": if begin == 0 { 1 } else { 0 },
                    "orderlist": 1,
                    "song_begin": begin,
                    "song_num": PAGE_SIZE,
                    "onlysonglist": if begin == 0 { 0 } else { 1 },
                    "enc_host_uin": ""
                }
            }
        });

        let resp = api_client.post_musicu(&payload, credential).await?;
        let Some(data) = resp.pointer("/req_0/data") else {
            if begin == 0 {
                return Err("获取歌单详情失败".to_string());
            }
            break;
        };

        if begin == 0 {
            if let Some(dirinfo) = data.get("dirinfo") {
                if let Some(t) = dirinfo.get("title").and_then(Value::as_str) {
                    if !t.trim().is_empty() {
                        title = t.trim().to_string();
                    }
                }
                if let Some(desc) = dirinfo.get("desc").and_then(Value::as_str) {
                    description = strip_html_tags(desc);
                }
                if let Some(nick) = dirinfo.pointer("/creator/nick").and_then(Value::as_str) {
                    creator = nick.trim().to_string();
                }
                cover_url = dirinfo
                    .get("picurl")
                    .or_else(|| dirinfo.get("picurl2"))
                    .and_then(Value::as_str)
                    .and_then(proxied_cover_url);
                total_count = dirinfo
                    .get("songnum")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
            }
        }

        let Some(songlist) = data.get("songlist").and_then(Value::as_array) else {
            break;
        };
        let batch_len = songlist.len();
        for item in songlist {
            if let Some(track) = parse_qq_song(item, liked_mids) {
                if seen_ids.insert(track.id.clone()) {
                    tracks.push(track);
                }
            }
        }

        begin += batch_len;
        if batch_len < PAGE_SIZE || (total_count > 0 && begin >= total_count) {
            break;
        }
    }

    if total_count == 0 {
        total_count = tracks.len();
    }

    Ok(PlaylistDetailData {
        id: disstid.to_string(),
        title,
        description,
        creator,
        cover_url,
        total_count,
        tracks,
    })
}

/// 获取专辑详情与专辑曲目
pub async fn fetch_album_detail(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    album_mid: &str,
    liked_mids: &HashSet<String>,
) -> Result<AlbumDetailData, String> {
    let uin_str = credential
        .map(Credential::effective_uin_string)
        .unwrap_or_else(|| "0".to_string());

    let payload = json!({
        "comm": {
            "ct": 24,
            "cv": 0,
            "format": "json",
            "uin": uin_str,
            "QIMEI36": api_client.qimei(),
        },
        "detail": {
            "module": "music.musichallAlbum.AlbumInfoServer",
            "method": "GetAlbumDetail",
            "param": {
                "albumMid": album_mid
            }
        },
        "songs": {
            "module": "music.musichallAlbum.AlbumSongList",
            "method": "GetAlbumSongList",
            "param": {
                "albumMid": album_mid,
                "begin": 0,
                "num": 200,
                "order": 2
            }
        }
    });

    let resp = api_client.post_musicu(&payload, credential).await?;
    let detail_data = resp.pointer("/detail/data");
    let song_list = resp
        .pointer("/songs/data/songList")
        .and_then(Value::as_array);

    let mut tracks = Vec::new();
    if let Some(arr) = song_list {
        for item in arr {
            if let Some(track) = parse_qq_song(item, liked_mids) {
                tracks.push(track);
            }
        }
    }

    let name = detail_data
        .and_then(|d| d.pointer("/basicInfo/albumName"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| tracks.first().map(|t| t.album.clone()))
        .unwrap_or_else(|| "专辑详情".to_string());

    let artist = detail_data
        .and_then(|d| d.pointer("/singer/singerList"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.get("name").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" / ")
        })
        .filter(|s| !s.is_empty())
        .or_else(|| tracks.first().map(|t| t.artist.clone()))
        .unwrap_or_else(|| "未知歌手".to_string());

    let singer_mid = detail_data
        .and_then(|d| d.pointer("/singer/singerList/0/mid"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| tracks.first().and_then(|t| t.singer_mid.clone()));

    let publish_time = detail_data
        .and_then(|d| d.pointer("/basicInfo/publishDate"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let company = detail_data
        .and_then(|d| d.pointer("/company/name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let description = detail_data
        .and_then(|d| d.pointer("/basicInfo/desc"))
        .and_then(Value::as_str)
        .map(strip_html_tags)
        .unwrap_or_default();

    Ok(AlbumDetailData {
        mid: album_mid.to_string(),
        name,
        artist,
        singer_mid,
        publish_time,
        company,
        description,
        cover_url: album_cover_url(album_mid, 300),
        tracks,
    })
}

/// 获取歌手详情与热门单曲
pub async fn fetch_singer_detail(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    singer_mid: &str,
    liked_mids: &HashSet<String>,
) -> Result<SingerDetailData, String> {
    let uin_str = credential
        .map(Credential::effective_uin_string)
        .unwrap_or_else(|| "0".to_string());

    let payload = json!({
        "comm": {
            "ct": 24,
            "cv": 0,
            "format": "json",
            "uin": uin_str,
            "QIMEI36": api_client.qimei(),
        },
        "info": {
            "module": "music.musichallSinger.SingerInfoInter",
            "method": "GetSingerDetail",
            "param": {
                "singer_mids": [singer_mid],
                "ex_singer": 1,
                "wiki_singer": 1,
                "group_singer": 0,
                "pic": 1,
                "photos": 0
            }
        },
        "songs": {
            "module": "music.musichallSong.SongListInter",
            "method": "GetSingerSongList",
            "param": {
                "singerMid": singer_mid,
                "begin": 0,
                "num": 100,
                "order": 1
            }
        }
    });

    let resp = api_client.post_musicu(&payload, credential).await?;
    let singer_node = resp.pointer("/info/data/singer_list/0");
    let song_arr = resp
        .pointer("/songs/data/songList")
        .and_then(Value::as_array);

    let mut tracks = Vec::new();
    if let Some(arr) = song_arr {
        for item in arr {
            if let Some(track) = parse_qq_song(item, liked_mids) {
                tracks.push(track);
            }
        }
    }

    let name = singer_node
        .and_then(|s| s.pointer("/basic_info/name"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| tracks.first().map(|t| t.artist.clone()))
        .unwrap_or_else(|| "歌手详情".to_string());

    let description = singer_node
        .and_then(|s| s.pointer("/ex_info/desc"))
        .and_then(Value::as_str)
        .map(strip_html_tags)
        .unwrap_or_default();

    let total_songs = resp
        .pointer("/songs/data/totalNum")
        .and_then(Value::as_u64)
        .unwrap_or(tracks.len() as u64);

    let avatar_url = singer_node
        .and_then(|s| s.pointer("/pic/pic"))
        .and_then(Value::as_str)
        .and_then(proxied_cover_url)
        .or_else(|| singer_cover_url(singer_mid, 300));

    Ok(SingerDetailData {
        mid: singer_mid.to_string(),
        name,
        description,
        avatar_url,
        total_songs,
        tracks,
    })
}

/// 通过 `music.trackInfo.UniformRuleCtrl.CgiGetTrackInfo` 补全曲目的真实数字 `songId` 与 `songType`
/// （若偶发缺失再回退 `music.pf_song_detail_svr.get_song_detail_yqq`），绝不将 `songId: 0` 发给写入接口。
pub async fn fetch_track_identity_by_mid(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    song_mid: &str,
) -> Result<ResolvedSongIdentity, String> {
    let trimmed_mid = song_mid.trim();
    if trimmed_mid.is_empty() {
        return Err("缺少有效的曲目 mid，无法补全官方歌曲编号".to_string());
    }

    let primary_payload = json!({
        "comm": api_client.build_auth_comm(credential),
        "req_0": {
            "module": "music.trackInfo.UniformRuleCtrl",
            "method": "CgiGetTrackInfo",
            "param": {
                "mids": [trimmed_mid],
                "types": [0]
            }
        }
    });

    if let Ok(raw) = api_client.post_musicu_u6(&primary_payload, credential).await {
        if let Some(identity) = parse_track_identity_from_json(&raw.json) {
            eprintln!(
                "[api/library] CgiGetTrackInfo resolved mid={trimmed_mid} songId={} songType={}",
                identity.song_id, identity.song_type
            );
            return Ok(identity);
        }
    }

    // 兜底：若 CgiGetTrackInfo 未返回有效 ID，再回退旧详情接口
    let fallback_payload = json!({
        "comm": api_client.build_auth_comm(credential),
        "req_0": {
            "module": "music.pf_song_detail_svr",
            "method": "get_song_detail_yqq",
            "param": {
                "song_mid": trimmed_mid,
                "song_type": 0
            }
        }
    });

    let raw = api_client.post_musicu_u6(&fallback_payload, credential).await?;
    parse_track_identity_from_json(&raw.json)
        .ok_or_else(|| "未能解析该歌曲的官方数字编号".to_string())
}

fn parse_track_identity_from_json(root: &Value) -> Option<ResolvedSongIdentity> {
    let node = root
        .pointer("/req_0/data/tracks/0")
        .or_else(|| root.pointer("/req_0/data/track_info"))?;
    let song_id = node
        .get("id")
        .or_else(|| node.get("songid"))
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
        .filter(|&id| id > 0)?;
    let song_type = node
        .get("type")
        .or_else(|| node.get("songtype"))
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
        .unwrap_or(0);
    Some(ResolvedSongIdentity {
        song_id,
        song_type,
        resolved_via_track_info: true,
    })
}

/// 写入前统一校验曲目数字 `songId`：若缺失或为 `0`，强制调用 `CgiGetTrackInfo` 补全真实 `songId` 与 `songType`
pub async fn resolve_track_write_identity(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    song_id: Option<u64>,
    song_mid: Option<&str>,
) -> Result<ResolvedSongIdentity, String> {
    if let Some(id) = song_id.filter(|v| *v > 0) {
        return Ok(ResolvedSongIdentity {
            song_id: id,
            song_type: 0,
            resolved_via_track_info: false,
        });
    }
    let Some(mid) = song_mid.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err("该歌曲缺少官方在线编号，无法写入云端歌单".to_string());
    };
    fetch_track_identity_by_mid(api_client, credential, mid).await
}

/// 构造 `music.musicasset.PlaylistDetailWrite` 专用鉴权 `comm`
/// - `dirId == 201`（我喜欢）走 `musics.fcg?encoding=ag-1` 时携带完整网页端字段：
///   `ct: 24`、`cv: 4747474`、`needNewCode: 1`、`g_tk`、`g_tk_new_20200303`、`uin`、`authst`、`tmeLoginType`
pub fn build_playlist_write_comm(
    api_client: &QqMusicClient,
    credential: &Credential,
    is_favorites_ag1: bool,
) -> Value {
    let uin_str = credential.effective_uin_string();
    let g_tk = hash33(&credential.musickey, 5381);

    let mut comm = if is_favorites_ag1 {
        json!({
            "ct": 24,
            "cv": 4747474,
            "format": "json",
            "inCharset": "utf-8",
            "outCharset": "utf-8",
            "uin": uin_str,
            "needNewCode": 1,
            "g_tk": g_tk,
            "g_tk_new_20200303": g_tk,
            "authst": credential.musickey,
            "tmeLoginType": credential.login_type.tme_login_type_str(),
            "tmeAppID": "qqmusic",
            "QIMEI36": api_client.qimei(),
        })
    } else {
        json!({
            "ct": 24,
            "cv": 4747474,
            "g_tk": g_tk,
            "uin": uin_str,
            "authst": credential.musickey,
            "tmeLoginType": credential.login_type.tme_login_type_str(),
            "tmeAppID": "qqmusic",
            "format": "json",
            "inCharset": "utf-8",
            "outCharset": "utf-8",
            "QIMEI36": api_client.qimei(),
        })
    };

    if credential.login_type == LoginType::Wechat {
        if let Some(obj) = comm.as_object_mut() {
            obj.insert("wid".to_string(), json!(uin_str));
            if !credential.openid.is_empty() {
                obj.insert("openid".to_string(), json!(credential.openid));
            }
        }
    }

    comm
}

/// 构造干净的标准 `PlaylistDetailWrite` (`AddSonglist` / `DelSonglist`) 请求体：
/// - `dirId == 201`（我喜欢）严格使用 `{ dirId: 201, v_songInfo: [{ songId, songType }] }`（不含 `tid` 与 `bFmtUtf8`）
pub fn build_playlist_modify_payload(
    api_client: &QqMusicClient,
    credential: &Credential,
    dir_id: i64,
    songs: &[ResolvedSongIdentity],
    is_add: bool,
) -> Value {
    let method = if is_add { "AddSonglist" } else { "DelSonglist" };
    let v_song_info: Vec<Value> = songs
        .iter()
        .map(|s| {
            json!({
                "songId": s.song_id,
                "songType": s.song_type
            })
        })
        .collect();

    json!({
        "comm": build_playlist_write_comm(api_client, credential, dir_id == 201),
        "req_0": {
            "module": "music.musicasset.PlaylistDetailWrite",
            "method": method,
            "param": {
                "dirId": dir_id,
                "v_songInfo": v_song_info
            }
        }
    })
}

/// 在个人官方账号下新建自建歌单（`music.musicasset.PlaylistBaseWrite.AddPlaylist`）
pub async fn playlist_create(
    api_client: &QqMusicClient,
    credential: &Credential,
    name: &str,
) -> Result<CreatedPlaylistInfo, String> {
    let clean_name = name.trim();
    if clean_name.is_empty() {
        return Err("歌单名称不能为空".to_string());
    }

    let payload = json!({
        "comm": build_playlist_write_comm(api_client, credential, false),
        "req_0": {
            "module": "music.musicasset.PlaylistBaseWrite",
            "method": "AddPlaylist",
            "param": {
                "dirName": clean_name,
                "bFmtUtf8": true,
                "desc": "",
                "tag": [],
                "picUrl": ""
            }
        }
    });

    let raw = api_client.post_musicu_u6(&payload, Some(credential)).await?;
    let top_code = raw.json.get("code").and_then(Value::as_i64).unwrap_or(-1);
    let req_code = raw
        .json
        .pointer("/req_0/code")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    eprintln!(
        "[api/library] create_playlist http={} top_code={top_code} req_code={req_code}",
        raw.http_status
    );

    if top_code != 0 || req_code != 0 {
        let code = if req_code != 0 { req_code } else { top_code };
        let msg = raw
            .json
            .pointer("/req_0/data/msg")
            .and_then(Value::as_str)
            .unwrap_or("请确认登录态有效后重试");
        return Err(format!("新建歌单失败 (code={code})：{msg}"));
    }

    let data = raw.json.pointer("/req_0/data");
    let dir_id = data
        .and_then(|d| d.get("dirId").or_else(|| d.get("dirid")))
        .and_then(Value::as_i64);
    let playlist_id = data
        .and_then(|d| d.get("tid").or_else(|| d.get("dissId")))
        .and_then(|v| {
            v.as_u64()
                .map(|n| n.to_string())
                .or_else(|| v.as_str().map(ToString::to_string))
        })
        .filter(|s| !s.is_empty() && s != "0");

    Ok(CreatedPlaylistInfo {
        dir_id,
        playlist_id,
        name: clean_name.to_string(),
    })
}

/// 向官方个人自建歌单添加歌曲（`music.musicasset.PlaylistDetailWrite.AddSonglist`，内置 `code=2001` 自动重试）
pub async fn playlist_add_songs(
    api_client: &QqMusicClient,
    credential: &Credential,
    dir_id: i64,
    songs: &[ResolvedSongIdentity],
) -> Result<(), PlaylistWriteError> {
    playlist_modify_songs(api_client, credential, dir_id, songs, true).await
}

/// 从官方个人自建歌单移除歌曲（`music.musicasset.PlaylistDetailWrite.DelSonglist`，内置 `code=2001` 自动重试）
pub async fn playlist_remove_songs(
    api_client: &QqMusicClient,
    credential: &Credential,
    dir_id: i64,
    songs: &[ResolvedSongIdentity],
) -> Result<(), PlaylistWriteError> {
    playlist_modify_songs(api_client, credential, dir_id, songs, false).await
}

/// 同步收藏 / 取消收藏单曲至官方“我喜欢”（`dirId = 201`，内置 `code=2001` 自动重试）
pub async fn sync_online_favorite(
    api_client: &QqMusicClient,
    credential: &Credential,
    song: ResolvedSongIdentity,
    like: bool,
) -> Result<(), PlaylistWriteError> {
    if song.song_id == 0 {
        return Err(PlaylistWriteError {
            code: None,
            message: "缺少官方歌曲编号，无法同步红心状态".to_string(),
            auth_expired: false,
        });
    }
    playlist_modify_songs(api_client, credential, 201, &[song], like).await
}

/// 回读云端真实歌单详情并核对目标歌曲是否存在（用于写入报错后的权威对账，防止假删或误报）
pub async fn verify_track_in_cloud_playlist(
    api_client: &QqMusicClient,
    credential: &Credential,
    disstid: u64,
    song_mid: Option<&str>,
    song_id: u64,
) -> Result<(bool, PlaylistDetailData), String> {
    let detail = fetch_playlist_detail(api_client, Some(credential), disstid, &HashSet::new()).await?;
    let target_mid = song_mid.map(str::trim).filter(|s| !s.is_empty());
    let present = detail.tracks.iter().any(|t| {
        let mid_match = target_mid
            .is_some_and(|m| t.song_mid.as_deref().map(str::trim) == Some(m));
        let id_match = song_id > 0 && t.song_id == Some(song_id);
        mid_match || id_match
    });
    Ok((present, detail))
}

async fn playlist_modify_songs(
    api_client: &QqMusicClient,
    credential: &Credential,
    dir_id: i64,
    songs: &[ResolvedSongIdentity],
    is_add: bool,
) -> Result<(), PlaylistWriteError> {
    if dir_id <= 0 {
        return Err(PlaylistWriteError {
            code: None,
            message: "目标歌单目录编号无效".to_string(),
            auth_expired: false,
        });
    }
    let valid_songs: Vec<ResolvedSongIdentity> = songs
        .iter()
        .copied()
        .filter(|s| s.song_id > 0)
        .collect();
    if valid_songs.is_empty() {
        return Err(PlaylistWriteError {
            code: None,
            message: "缺少有效的官方歌曲编号".to_string(),
            auth_expired: false,
        });
    }

    let method = if is_add { "AddSonglist" } else { "DelSonglist" };
    let action_name = if is_add {
        "添加歌曲到歌单"
    } else {
        "从歌单移除歌曲"
    };
    let use_ag1 = dir_id == 201;
    let channel = if use_ag1 { "musics-ag1" } else { "musicu" };
    let first_song = valid_songs[0];
    let payload = build_playlist_modify_payload(api_client, credential, dir_id, &valid_songs, is_add);

    const MAX_ATTEMPTS: usize = 3;
    let mut last_err = PlaylistWriteError {
        code: None,
        message: format!("{action_name}失败"),
        auth_expired: false,
    };

    for attempt in 1..=MAX_ATTEMPTS {
        let send_res = if use_ag1 {
            api_client.call_musics_ag1(&payload, Some(credential)).await
        } else {
            api_client.post_musicu_u6(&payload, Some(credential)).await
        };

        let raw = match send_res {
            Ok(r) => r,
            Err(err) => {
                eprintln!(
                    "[api/library] {method} channel={channel} dirId={dir_id} songId={} songType={} attempt={attempt}/{MAX_ATTEMPTS} transport_err={err}",
                    first_song.song_id, first_song.song_type
                );
                return Err(PlaylistWriteError {
                    code: None,
                    message: format!("{action_name}失败：{err}"),
                    auth_expired: false,
                });
            }
        };

        let top_code = raw.json.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let req_code = raw
            .json
            .pointer("/req_0/code")
            .and_then(Value::as_i64)
            .unwrap_or(-1);
        let ret_code = raw
            .json
            .pointer("/req_0/data/retCode")
            .or_else(|| raw.json.pointer("/req_0/data/retcode"))
            .or_else(|| raw.json.pointer("/req_0/data/code"))
            .and_then(Value::as_i64);

        eprintln!(
            "[api/library] {method} channel={channel} dirId={dir_id} songId={} songType={} attempt={attempt}/{MAX_ATTEMPTS} top_code={top_code} req_code={req_code} retCode={ret_code:?}",
            first_song.song_id, first_song.song_type
        );

        // 严格三层状态校验：外层 code == 0、业务块 req_0.code == 0、内层 data.retCode == 0
        if top_code == 0 && req_code == 0 && ret_code.unwrap_or(0) == 0 {
            return Ok(());
        }

        let effective_code = if req_code != 0 {
            req_code
        } else if top_code != 0 {
            top_code
        } else {
            ret_code.unwrap_or(-1)
        };

        // 严格把 code=80105 / code=2000 归类为业务/签名错误，绝不误判为登录过期
        let auth_expired = effective_code != 80105
            && effective_code != 2000
            && (is_auth_expired_code(top_code) || is_auth_expired_code(req_code));
        last_err = PlaylistWriteError {
            code: Some(effective_code),
            message: format!("{action_name}失败 (code={effective_code})"),
            auth_expired,
        };

        // 针对 QQ 音乐间歇性 code=2001：间隔 300ms 自动重试最多 2 次（总共最多 3 次尝试）
        if effective_code == 2001 && attempt < MAX_ATTEMPTS {
            tokio::time::sleep(Duration::from_millis(300)).await;
            continue;
        }
        break;
    }

    Err(last_err)
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::client::NetworkProxyConfig;

    #[test]
    fn filters_hidden_and_system_created_playlists() {
        assert!(!is_visible_created_playlist(201, Some(1), "123456", "我喜欢"));
        assert!(!is_visible_created_playlist(12, Some(0), "123456", "隐藏歌单"));
        assert!(!is_visible_created_playlist(205, Some(1), "123456", "QZone背景音乐"));
        assert!(!is_visible_created_playlist(202, Some(1), "123456", "默认列表"));
        assert!(!is_visible_created_playlist(3, Some(1), "0", "无效歌单"));
        assert!(!is_visible_created_playlist(3, Some(1), "98765", "   "));
        assert!(is_visible_created_playlist(5, Some(1), "902837465", "纯音乐"));
        assert!(is_visible_created_playlist(8, None, "902837466", "深夜单曲"));
    }

    #[test]
    fn playlist_detail_write_payload_has_clean_params_and_gtk_comm() {
        let client = QqMusicClient::new(
            "test-qimei".to_string(),
            "test-guid".to_string(),
            NetworkProxyConfig::default(),
        )
        .expect("client init");
        let cred = Credential {
            login_type: LoginType::Wechat,
            musicid: 123456789,
            str_musicid: "123456789".to_string(),
            musickey: "W_X_TEST_KEY".to_string(),
            refresh_key: String::new(),
            refresh_idx: "1".to_string(),
            openid: "oTestOpenId".to_string(),
            unionid: String::new(),
            encrypt_uin: String::new(),
            expires_at: 0,
        };
        let song = ResolvedSongIdentity {
            song_id: 97773,
            song_type: 0,
            resolved_via_track_info: true,
        };

        let payload = build_playlist_modify_payload(&client, &cred, 201, &[song], false);
        assert_eq!(payload.pointer("/comm/ct").and_then(Value::as_i64), Some(24));
        assert_eq!(
            payload.pointer("/comm/cv").and_then(Value::as_i64),
            Some(4747474)
        );
        assert_eq!(
            payload.pointer("/comm/g_tk").and_then(Value::as_i64),
            Some(hash33("W_X_TEST_KEY", 5381))
        );
        assert_eq!(
            payload.pointer("/comm/g_tk_new_20200303").and_then(Value::as_i64),
            Some(hash33("W_X_TEST_KEY", 5381))
        );
        assert_eq!(
            payload.pointer("/comm/needNewCode").and_then(Value::as_i64),
            Some(1)
        );
        assert_eq!(
            payload.pointer("/comm/tmeLoginType").and_then(Value::as_str),
            Some("1")
        );
        assert!(!is_auth_expired_code(80105));
        assert!(!is_auth_expired_code(2000));
        assert!(is_auth_expired_code(1000));
        assert_eq!(
            payload.pointer("/req_0/module").and_then(Value::as_str),
            Some("music.musicasset.PlaylistDetailWrite")
        );
        assert_eq!(
            payload.pointer("/req_0/method").and_then(Value::as_str),
            Some("DelSonglist")
        );
        let param_obj = payload
            .pointer("/req_0/param")
            .and_then(Value::as_object)
            .expect("param object");
        assert_eq!(param_obj.len(), 2, "dirId=201 param should only contain dirId and v_songInfo");
        assert!(!param_obj.contains_key("tid"));
        assert!(!param_obj.contains_key("bFmtUtf8"));
        assert_eq!(param_obj.get("dirId").and_then(Value::as_i64), Some(201));
        assert_eq!(
            payload.pointer("/req_0/param/v_songInfo/0/songId").and_then(Value::as_u64),
            Some(97773)
        );
        assert_eq!(
            payload.pointer("/req_0/param/v_songInfo/0/songType").and_then(Value::as_u64),
            Some(0)
        );
    }

    #[test]
    fn parses_track_identity_from_cgi_get_track_info() {
        let resp = json!({
            "code": 0,
            "req_0": {
                "code": 0,
                "data": {
                    "tracks": [
                        { "id": 4830342, "type": 111, "mid": "001MockMid" }
                    ]
                }
            }
        });
        let id = parse_track_identity_from_json(&resp).expect("should parse track identity");
        assert_eq!(id.song_id, 4830342);
        assert_eq!(id.song_type, 111);
        assert!(id.resolved_via_track_info);
    }
}
