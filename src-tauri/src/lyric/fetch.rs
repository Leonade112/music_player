//! 官方 QRC 逐字歌词拉取、LRC 兜底、本地 `.lrc` / 内嵌歌词读取与 SQLite 持久化缓存。

use std::fs;
use std::path::Path;

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use lofty::file::TaggedFileExt;
use lofty::probe::Probe;
use lofty::tag::ItemKey;
use serde_json::{json, Value};

use crate::api::client::QqMusicClient;
use crate::api::credential::Credential;
use crate::core::state::{TrackSourceKind, TrackSummary};
use crate::lyric::decrypt::decrypt_lyric_payload;
use crate::lyric::parser::{parse_lyric_document, LyricDocument, LyricKind};
use crate::storage::db::StorageDb;

/// 为指定曲目获取完整歌词（在线优先查 SQLite 缓存 -> `GetPlayLyricInfo` QRC -> 传统 LRC 兜底；本地读同名 `.lrc` 或内嵌标签）
pub async fn fetch_lyrics_for_track(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    storage: &StorageDb,
    track: &TrackSummary,
) -> LyricDocument {
    // 1. 本地曲目优先检查同目录同名 `.lrc` 文件或内嵌歌词标签
    if track.source_kind == TrackSourceKind::Local || track.is_local {
        if let Some(ref fp) = track.file_path {
            let path = Path::new(fp);
            if let Some(local_doc) = load_local_lyric_for_file(&track.id, path) {
                return local_doc;
            }
        }
        // 已下载歌曲若保留了 song_mid，也可继续复用在线歌词缓存
        if track.song_mid.is_none() {
            return empty_lyric_doc(&track.id, None, "本地音频暂无歌词");
        }
    }

    if track.source_kind == TrackSourceKind::Builtin {
        return empty_lyric_doc(&track.id, None, "内建试音");
    }

    let Some(song_mid) = track.song_mid.clone().filter(|s| !s.trim().is_empty()) else {
        return empty_lyric_doc(&track.id, None, "暂无歌词");
    };

    // 2. 优先命中 SQLite `lyric_cache` 零延迟秒开
    if let Ok(Some(mut cached)) = storage.load_lyric_cache(&song_mid) {
        cached.track_id = track.id.clone();
        return cached;
    }

    // 3. 主通道：调用 `music.musichallSong.PlayLyricInfo.GetPlayLyricInfo` 拉取加密 QRC 逐字原文 + 翻译 + 罗马音
    let qrc_attempt = fetch_play_lyric_info(api_client, credential, track, &song_mid, true).await;
    if let Ok(doc) = qrc_attempt {
        if !doc.lines.is_empty() || doc.kind == LyricKind::Instrumental {
            let _ = storage.save_lyric_cache(&song_mid, &doc);
            return doc;
        }
    }

    // 4. 降级通道 A：同一接口请求非加密 LRC（`crypt: 0, qrc: 0`）
    if let Ok(doc) = fetch_play_lyric_info(api_client, credential, track, &song_mid, false).await {
        if !doc.lines.is_empty() || doc.kind == LyricKind::Instrumental {
            let _ = storage.save_lyric_cache(&song_mid, &doc);
            return doc;
        }
    }

    // 5. 降级通道 B：经典 `fcg_query_lyric_new.fcg`（兼容老歌 LRC + 翻译）
    if let Ok(doc) = fetch_legacy_lrc(api_client, credential, &track.id, &song_mid).await {
        if !doc.lines.is_empty() || doc.kind == LyricKind::Instrumental {
            let _ = storage.save_lyric_cache(&song_mid, &doc);
            return doc;
        }
    }

    empty_lyric_doc(&track.id, Some(song_mid), "暂无歌词")
}

async fn fetch_play_lyric_info(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    track: &TrackSummary,
    song_mid: &str,
    use_qrc_crypt: bool,
) -> Result<LyricDocument, String> {
    let song_name_b64 = BASE64_STANDARD.encode(track.title.as_bytes());
    let singer_name_b64 = BASE64_STANDARD.encode(track.artist.as_bytes());
    let album_name_b64 = BASE64_STANDARD.encode(track.album.as_bytes());

    let mut param = json!({
        "songMID": song_mid,
        "songName": song_name_b64,
        "singerName": singer_name_b64,
        "albumName": album_name_b64,
        "crypt": if use_qrc_crypt { 1 } else { 0 },
        "qrc": if use_qrc_crypt { 1 } else { 0 },
        "trans": 1,
        "roma": 1,
        "qrc_t": 0,
        "lrc_t": 0,
        "trans_t": 0,
        "roma_t": 0,
        "type": 0,
        "interval": track.duration_ms / 1_000,
    });

    if let Some(song_id) = track.song_id.filter(|id| *id > 0) {
        if let Some(obj) = param.as_object_mut() {
            obj.insert("songID".to_string(), json!(song_id));
        }
    }

    let payload = json!({
        "comm": api_client.build_auth_comm(credential),
        "req_0": {
            "module": "music.musichallSong.PlayLyricInfo",
            "method": "GetPlayLyricInfo",
            "param": param,
        }
    });

    let raw = api_client.post_musicu_u6(&payload, credential).await?;
    let req_code = raw
        .json
        .pointer("/req_0/code")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    let data = raw
        .json
        .pointer("/req_0/data")
        .ok_or_else(|| format!("GetPlayLyricInfo 缺少 data (code={req_code})"))?;

    let raw_lyric = data
        .get("lyric")
        .and_then(Value::as_str)
        .unwrap_or("");
    let raw_trans = data
        .get("trans")
        .and_then(Value::as_str)
        .unwrap_or("");
    let raw_roma = data
        .get("roma")
        .and_then(Value::as_str)
        .unwrap_or("");

    let decoded_lyric = decrypt_lyric_payload(raw_lyric)?;
    let decoded_trans = if raw_trans.trim().is_empty() {
        None
    } else {
        decrypt_lyric_payload(raw_trans).ok().filter(|s| !s.trim().is_empty())
    };
    let decoded_roma = if raw_roma.trim().is_empty() {
        None
    } else {
        decrypt_lyric_payload(raw_roma).ok().filter(|s| !s.trim().is_empty())
    };

    let doc = parse_lyric_document(
        &track.id,
        Some(song_mid.to_string()),
        &decoded_lyric,
        decoded_trans.as_deref(),
        decoded_roma.as_deref(),
        if use_qrc_crypt { "QRC 逐字" } else { "官方 LRC" },
    );

    eprintln!(
        "[lyric] GetPlayLyricInfo mid={song_mid} qrc={use_qrc_crypt} code={req_code} kind={:?} lines={} trans={} roma={}",
        doc.kind,
        doc.lines.len(),
        doc.has_trans,
        doc.has_roma
    );

    Ok(doc)
}

async fn fetch_legacy_lrc(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    track_id: &str,
    song_mid: &str,
) -> Result<LyricDocument, String> {
    let url = format!(
        "https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={song_mid}&format=json&inCharset=utf8&outCharset=utf-8&nobase64=0"
    );
    let resp = api_client.get_json_with_cred(&url, credential).await?;
    let raw_lyric = resp.get("lyric").and_then(Value::as_str).unwrap_or("");
    let raw_trans = resp.get("trans").and_then(Value::as_str).unwrap_or("");

    let decoded_lyric = decrypt_lyric_payload(raw_lyric)?;
    let decoded_trans = if raw_trans.trim().is_empty() {
        None
    } else {
        decrypt_lyric_payload(raw_trans).ok().filter(|s| !s.trim().is_empty())
    };

    Ok(parse_lyric_document(
        track_id,
        Some(song_mid.to_string()),
        &decoded_lyric,
        decoded_trans.as_deref(),
        None,
        "官方 LRC",
    ))
}

fn load_local_lyric_for_file(track_id: &str, audio_path: &Path) -> Option<LyricDocument> {
    // 1. 检查同目录同名 .lrc 文件
    let sidecar_lrc = audio_path.with_extension("lrc");
    if sidecar_lrc.is_file() {
        if let Ok(bytes) = fs::read(&sidecar_lrc) {
            let text = String::from_utf8_lossy(&bytes);
            let doc = parse_lyric_document(track_id, None, &text, None, None, "本地 LRC");
            if !doc.lines.is_empty() {
                return Some(doc);
            }
        }
    }

    // 2. 读取音频文件内嵌 USLT / Lyrics 标签
    if let Ok(probe) = Probe::open(audio_path) {
        if let Ok(tagged) = probe.read() {
            if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
                if let Some(embedded) = tag.get_string(&ItemKey::Lyrics) {
                    let doc =
                        parse_lyric_document(track_id, None, embedded, None, None, "内嵌歌词");
                    if !doc.lines.is_empty() {
                        return Some(doc);
                    }
                }
            }
        }
    }

    None
}

fn empty_lyric_doc(track_id: &str, song_mid: Option<String>, label: &str) -> LyricDocument {
    LyricDocument {
        track_id: track_id.to_string(),
        song_mid,
        kind: LyricKind::Plain,
        lines: Vec::new(),
        has_trans: false,
        has_roma: false,
        source_label: label.to_string(),
    }
}
