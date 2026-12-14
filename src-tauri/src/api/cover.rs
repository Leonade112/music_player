//! 专辑/歌单/歌手封面本地磁盘缓存与 Tauri 自定义协议（`qmcover`）异步处理器。
//!
//! 跨平台 URL 规则（Tauri v2 官方规范）：
//! - Windows WebView2: `http://qmcover.localhost/...`
//! - macOS / Linux:    `qmcover://localhost/...`
//!
//! 前端仅引用本机 `qmcover` 地址，由 Rust 优先命中 `app_cache_dir/covers/` 磁盘缓存，
//! 未命中时由 Rust 携带合法 Referer 拉取官方 CDN 图片并落盘，零防盗链裂图且零 Base64 IPC 开销。

use std::fs;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use tauri::http::{header, Response, StatusCode};
use tauri::{Manager, Runtime, UriSchemeContext, UriSchemeResponder};

use crate::api::client::{detect_image_mime, QqMusicClient};
use crate::storage::db::StorageDb;

pub const COVER_SCHEME: &str = "qmcover";

fn scheme_origin() -> &'static str {
    if cfg!(target_os = "windows") {
        "http://qmcover.localhost"
    } else {
        "qmcover://localhost"
    }
}

pub fn album_cover_url(album_mid: &str, size: u32) -> Option<String> {
    let trimmed = album_mid.trim();
    if trimmed.is_empty() || trimmed == "0000000000000000" {
        return None;
    }
    Some(format!(
        "{}/album/{}?size={}",
        scheme_origin(),
        trimmed,
        size.clamp(150, 800)
    ))
}

pub fn singer_cover_url(singer_mid: &str, size: u32) -> Option<String> {
    let trimmed = singer_mid.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(format!(
        "{}/singer/{}?size={}",
        scheme_origin(),
        trimmed,
        size.clamp(150, 800)
    ))
}

pub fn proxied_cover_url(remote_url: &str) -> Option<String> {
    let normalized = normalize_remote_url(remote_url)?;
    if !is_allowed_official_image_host(&normalized) {
        return None;
    }
    let encoded = URL_SAFE_NO_PAD.encode(normalized.as_bytes());
    Some(format!("{}/url?u={encoded}", scheme_origin()))
}

fn normalize_remote_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("//") {
        Some(format!("https://{rest}"))
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        Some(format!("https://{rest}"))
    } else if trimmed.starts_with("https://") {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn is_allowed_official_image_host(url: &str) -> bool {
    let Some(without_scheme) = url.strip_prefix("https://") else {
        return false;
    };
    let host = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    host.ends_with(".gtimg.cn")
        || host.ends_with(".qpic.cn")
        || host.ends_with(".qq.com")
        || host.ends_with(".qlogo.cn")
        || host == "y.gtimg.cn"
        || host == "p.qpic.cn"
}

/// Tauri v2 `register_asynchronous_uri_scheme_protocol("qmcover", ...)` 处理器
pub fn handle_cover_protocol<R: Runtime>(
    ctx: UriSchemeContext<'_, R>,
    request: tauri::http::Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let app = ctx.app_handle().clone();
    let path = request.uri().path().to_string();
    let query = request.uri().query().unwrap_or("").to_string();

    tauri::async_runtime::spawn(async move {
        let Some((cache_key, remote_url)) = resolve_cover_target(&path, &query) else {
            responder.respond(empty_error_response(StatusCode::BAD_REQUEST));
            return;
        };

        let Some(storage) = app.try_state::<StorageDb>() else {
            responder.respond(empty_error_response(StatusCode::SERVICE_UNAVAILABLE));
            return;
        };
        let Some(api_client) = app.try_state::<QqMusicClient>() else {
            responder.respond(empty_error_response(StatusCode::SERVICE_UNAVAILABLE));
            return;
        };

        let cache_file = storage.covers_cache_dir().join(format!("{cache_key}.jpg"));

        // 1. 优先命中本地磁盘缓存
        if let Ok(bytes) = fs::read(&cache_file) {
            if !bytes.is_empty() {
                let _ = storage.touch_cache_entry(&cache_key);
                let (mime, _) = detect_image_mime(&bytes, "");
                responder.respond(image_ok_response(bytes, mime));
                return;
            }
        }

        // 2. 未命中则由 Rust 代理拉取并落盘到 covers 缓存目录
        match api_client.download_image_bytes(&remote_url).await {
            Ok((bytes, content_type)) => {
                let (mime, _) = detect_image_mime(&bytes, &content_type);
                let _ = fs::create_dir_all(storage.covers_cache_dir());
                if fs::write(&cache_file, &bytes).is_ok() {
                    let _ = storage.upsert_cache_entry(
                        &cache_key,
                        "cover",
                        &cache_file.to_string_lossy(),
                        bytes.len() as u64,
                        None,
                    );
                }
                responder.respond(image_ok_response(bytes, mime));
            }
            Err(_) => {
                responder.respond(empty_error_response(StatusCode::NOT_FOUND));
            }
        }
    });
}

fn resolve_cover_target(path: &str, query: &str) -> Option<(String, String)> {
    let trimmed = path.trim_start_matches('/');
    if let Some(mid) = trimmed.strip_prefix("album/") {
        let safe_mid = sanitize_id(mid);
        if safe_mid.is_empty() {
            return None;
        }
        let size = parse_query_param(query, "size")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(300)
            .clamp(150, 800);
        let key = format!("album_{safe_mid}_{size}");
        let url = format!(
            "https://y.gtimg.cn/music/photo_new/T002R{size}x{size}M000{safe_mid}.jpg?max_age=2592000"
        );
        return Some((key, url));
    }

    if let Some(mid) = trimmed.strip_prefix("singer/") {
        let safe_mid = sanitize_id(mid);
        if safe_mid.is_empty() {
            return None;
        }
        let size = parse_query_param(query, "size")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(300)
            .clamp(150, 800);
        let key = format!("singer_{safe_mid}_{size}");
        let url = format!(
            "https://y.gtimg.cn/music/photo_new/T001R{size}x{size}M000{safe_mid}.jpg?max_age=2592000"
        );
        return Some((key, url));
    }

    if trimmed == "url" {
        let encoded = parse_query_param(query, "u")?;
        let decoded = URL_SAFE_NO_PAD.decode(encoded.as_bytes()).ok()?;
        let remote = String::from_utf8(decoded).ok()?;
        if !is_allowed_official_image_host(&remote) {
            return None;
        }
        let key = format!("url_{:016x}", fnv1a_64(remote.as_bytes()));
        return Some((key, remote));
    }

    None
}

fn sanitize_id(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect()
}

fn parse_query_param(query: &str, name: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == name && !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn image_ok_response(bytes: Vec<u8>, mime: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "public, max-age=31536000")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(bytes)
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

fn empty_error_response(status: StatusCode) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(Vec::new())
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}
