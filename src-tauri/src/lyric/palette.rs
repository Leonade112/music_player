//! 基于 Rust `image` crate 的专辑封面主色调调色板提取器。
//!
//! 设计要点：
//! - 将封面快速缩放至 48x48（仅耗时数毫秒），过滤过暗、过白与低饱和背景噪点；
//! - 按 24 色相桶权重聚类提取 3 个和谐氛围色（`primary` / `secondary` / `accent`）；
//! - 将输出亮度与饱和度严格限幅钳制在深色磨砂玻璃沉浸色域，保证纯白歌词在任意封面下清晰护眼。

use std::fs;

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use image::imageops::FilterType;
use serde::{Deserialize, Serialize};

use crate::api::client::QqMusicClient;
use crate::core::state::TrackSummary;
use crate::storage::db::StorageDb;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CoverPalette {
    pub primary: String,
    pub secondary: String,
    pub accent: String,
}

impl Default for CoverPalette {
    fn default() -> Self {
        Self {
            primary: "#245c4b".to_string(),
            secondary: "#17353d".to_string(),
            accent: "#2d4c66".to_string(),
        }
    }
}

impl CoverPalette {
    /// 从曲目占位色构造温和的深邃兜底调色板（在真实封面解码前零闪烁过渡）
    pub fn from_fallback_accents(accent_a: &str, accent_b: &str) -> Self {
        let p = parse_hex_rgb(accent_a)
            .map(|(r, g, b)| {
                let (h, s, _) = rgb_to_hsl(r, g, b);
                hsl_to_hex(h, s.clamp(0.28, 0.56), 0.30)
            })
            .unwrap_or_else(|| "#245c4b".to_string());
        let s = parse_hex_rgb(accent_b)
            .map(|(r, g, b)| {
                let (h, sat, _) = rgb_to_hsl(r, g, b);
                hsl_to_hex(h, sat.clamp(0.24, 0.50), 0.21)
            })
            .unwrap_or_else(|| "#17353d".to_string());
        let a = parse_hex_rgb(accent_a)
            .map(|(r, g, b)| {
                let (h, sat, _) = rgb_to_hsl(r, g, b);
                hsl_to_hex((h + 28.0) % 360.0, sat.clamp(0.26, 0.54), 0.36)
            })
            .unwrap_or_else(|| "#2d4c66".to_string());

        Self {
            primary: p,
            secondary: s,
            accent: a,
        }
    }
}

#[derive(Default, Clone, Copy)]
struct HueBucket {
    weight: f32,
    hue_sin: f32,
    hue_cos: f32,
    sat_sum: f32,
    lum_sum: f32,
}

/// 从专辑封面原始图片字节（JPEG / PNG / WebP）提取柔和深邃的三色沉浸氛围调色板
pub fn extract_palette_from_bytes(image_bytes: &[u8]) -> Option<CoverPalette> {
    let img = image::load_from_memory(image_bytes).ok()?;
    let small = img.resize_exact(48, 48, FilterType::Triangle).to_rgba8();

    let mut buckets = [HueBucket::default(); 24];
    let mut fallback_r = 0.0f32;
    let mut fallback_g = 0.0f32;
    let mut fallback_b = 0.0f32;
    let mut fallback_count = 0.0f32;

    for pixel in small.pixels() {
        let [r, g, b, a] = pixel.0;
        if a < 128 {
            continue;
        }
        let (h, s, l) = rgb_to_hsl(r, g, b);
        fallback_r += f32::from(r);
        fallback_g += f32::from(g);
        fallback_b += f32::from(b);
        fallback_count += 1.0;

        // 过滤过暗、过白与极低饱和灰噪点
        if !(0.08..=0.90).contains(&l) || s < 0.11 {
            continue;
        }

        let bucket_idx = (((h / 15.0).floor() as usize) % 24).min(23);
        let mid_bonus = 1.0 - (l - 0.48).abs().min(0.48);
        let w = (0.35 + s * 1.45) * (0.45 + mid_bonus);
        let rad = h.to_radians();

        let bkt = &mut buckets[bucket_idx];
        bkt.weight += w;
        bkt.hue_sin += rad.sin() * w;
        bkt.hue_cos += rad.cos() * w;
        bkt.sat_sum += s * w;
        bkt.lum_sum += l * w;
    }

    let mut ranked: Vec<(f32, f32, f32, f32)> = buckets
        .iter()
        .filter(|b| b.weight > 0.01)
        .map(|b| {
            let avg_h = b.hue_sin.atan2(b.hue_cos).to_degrees().rem_euclid(360.0);
            let avg_s = b.sat_sum / b.weight;
            let avg_l = b.lum_sum / b.weight;
            (b.weight, avg_h, avg_s, avg_l)
        })
        .collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));

    // 若封面为纯黑白/极低饱和胶片风，生成克制温和的深青灰氛围色
    let Some(&(_, h1, s1, l1)) = ranked.first() else {
        if fallback_count <= 0.0 {
            return None;
        }
        let (h, s, _) = rgb_to_hsl(
            (fallback_r / fallback_count) as u8,
            (fallback_g / fallback_count) as u8,
            (fallback_b / fallback_count) as u8,
        );
        return Some(CoverPalette {
            primary: hsl_to_hex(h, s.clamp(0.14, 0.28), 0.28),
            secondary: hsl_to_hex((h + 18.0) % 360.0, s.clamp(0.12, 0.24), 0.19),
            accent: hsl_to_hex((h + 36.0) % 360.0, s.clamp(0.16, 0.30), 0.34),
        });
    };

    // 挑选色相差 >= 28° 的次主色，否则取优雅邻近色
    let (h2, s2) = ranked
        .iter()
        .skip(1)
        .find(|&&(_, h, _, _)| hue_distance(h1, h) >= 28.0)
        .map(|&(_, h, s, _)| (h, s))
        .unwrap_or(((h1 + 32.0) % 360.0, s1 * 0.85));

    // 挑选第 3 个柔和点缀色
    let (h3, s3) = ranked
        .iter()
        .skip(1)
        .find(|&&(_, h, _, _)| hue_distance(h1, h) >= 55.0 && hue_distance(h2, h) >= 28.0)
        .map(|&(_, h, s, _)| (h, s))
        .unwrap_or(((h1 + 332.0) % 360.0, s1 * 0.9));

    // 严格钳制在护眼深色玻璃磨砂色域，确保纯白歌词在任意封面下清晰通透
    let primary = hsl_to_hex(h1, s1.clamp(0.30, 0.62), (l1 * 0.65).clamp(0.24, 0.38));
    let secondary = hsl_to_hex(h2, s2.clamp(0.24, 0.54), 0.20);
    let accent = hsl_to_hex(h3, s3.clamp(0.28, 0.58), 0.34);

    Some(CoverPalette {
        primary,
        secondary,
        accent,
    })
}

/// 为当前曲目解析或从缓存加载封面主色调调色板（零阻塞主线程）
pub async fn resolve_palette_for_track(
    api_client: &QqMusicClient,
    storage: &StorageDb,
    track: &TrackSummary,
) -> CoverPalette {
    let fallback =
        CoverPalette::from_fallback_accents(&track.cover_accent, &track.cover_accent_secondary);

    let palette_key = if let Some(ref album_mid) = track.album_mid {
        if !album_mid.trim().is_empty() && album_mid != "0000000000000000" {
            format!("album_{}", album_mid.trim())
        } else {
            format!("track_{}", track.id)
        }
    } else {
        format!("track_{}", track.id)
    };

    // 1. 优先命中 SQLite 调色板持久化缓存
    if let Ok(Some(cached)) = storage.load_cover_palette(&palette_key) {
        return cached;
    }

    // 2. 获取封面图片原始字节（优先本地封面磁盘缓存 -> 在线官方封面 -> 本地内嵌 Data URL）
    let image_bytes: Option<Vec<u8>> = if let Some(ref album_mid) = track.album_mid {
        let safe_mid: String = album_mid
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if !safe_mid.is_empty() && safe_mid != "0000000000000000" {
            let cache_file = storage
                .covers_cache_dir()
                .join(format!("album_{safe_mid}_300.jpg"));
            if let Ok(bytes) = fs::read(&cache_file) {
                if !bytes.is_empty() {
                    Some(bytes)
                } else {
                    None
                }
            } else {
                let remote = format!(
                    "https://y.gtimg.cn/music/photo_new/T002R300x300M000{safe_mid}.jpg?max_age=2592000"
                );
                match api_client.download_image_bytes(&remote).await {
                    Ok((bytes, _)) => {
                        let _ = fs::create_dir_all(storage.covers_cache_dir());
                        if fs::write(&cache_file, &bytes).is_ok() {
                            let _ = storage.upsert_cache_entry(
                                &format!("album_{safe_mid}_300"),
                                "cover",
                                &cache_file.to_string_lossy(),
                                bytes.len() as u64,
                                None,
                            );
                        }
                        Some(bytes)
                    }
                    Err(_) => None,
                }
            }
        } else {
            None
        }
    } else {
        track
            .cover_data_url
            .as_deref()
            .and_then(decode_data_url_bytes)
    };

    let Some(bytes) = image_bytes else {
        return fallback;
    };

    let extracted = tauri::async_runtime::spawn_blocking(move || extract_palette_from_bytes(&bytes))
        .await
        .ok()
        .flatten();

    if let Some(palette) = extracted {
        let _ = storage.save_cover_palette(&palette_key, &palette);
        palette
    } else {
        fallback
    }
}

fn decode_data_url_bytes(data_url: &str) -> Option<Vec<u8>> {
    let (_, b64) = data_url.split_once(";base64,")?;
    BASE64_STANDARD.decode(b64.trim()).ok()
}

fn hue_distance(a: f32, b: f32) -> f32 {
    let diff = (a - b).abs() % 360.0;
    if diff > 180.0 {
        360.0 - diff
    } else {
        diff
    }
}

fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&clean[0..2], 16).ok()?;
    let g = u8::from_str_radix(&clean[2..4], 16).ok()?;
    let b = u8::from_str_radix(&clean[4..6], 16).ok()?;
    Some((r, g, b))
}

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let rf = f32::from(r) / 255.0;
    let gf = f32::from(g) / 255.0;
    let bf = f32::from(b) / 255.0;

    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let l = (max + min) * 0.5;
    let d = max - min;

    if d < 1e-5 {
        return (0.0, 0.0, l);
    }

    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };

    let mut h = if (max - rf).abs() < 1e-5 {
        (gf - bf) / d + if gf < bf { 6.0 } else { 0.0 }
    } else if (max - gf).abs() < 1e-5 {
        (bf - rf) / d + 2.0
    } else {
        (rf - gf) / d + 4.0
    };
    h *= 60.0;

    (h.rem_euclid(360.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

fn hsl_to_hex(h: f32, s: f32, l: f32) -> String {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());

    let (r1, g1, b1) = if hp < 1.0 {
        (c, x, 0.0)
    } else if hp < 2.0 {
        (x, c, 0.0)
    } else if hp < 3.0 {
        (0.0, c, x)
    } else if hp < 4.0 {
        (0.0, x, c)
    } else if hp < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };

    let m = l - c * 0.5;
    let r = ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    let g = ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    let b = ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8;

    format!("#{r:02x}{g:02x}{b:02x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgb, RgbImage};
    use std::io::Cursor;

    fn encode_solid_png(r: u8, g: u8, b: u8) -> Vec<u8> {
        let img = RgbImage::from_pixel(32, 32, Rgb([r, g, b]));
        let mut buf = Cursor::new(Vec::new());
        img.write_to(&mut buf, ImageFormat::Png).unwrap();
        buf.into_inner()
    }

    #[test]
    fn extracts_harmonious_dark_clamped_palette_for_vibrant_and_white_covers() {
        let vibrant_png = encode_solid_png(235, 190, 40);
        let p1 = extract_palette_from_bytes(&vibrant_png).expect("extract vibrant");
        assert!(p1.primary.starts_with('#') && p1.primary.len() == 7);
        let (r, g, b) = parse_hex_rgb(&p1.primary).unwrap();
        let (_, _, l) = rgb_to_hsl(r, g, b);
        assert!((0.20..=0.45).contains(&l), "luminance should stay safe for white text: {l}");

        // 纯白封面必须稳定回落至护眼深色域，绝不输出刺眼纯白
        let white_png = encode_solid_png(255, 255, 255);
        let p2 = extract_palette_from_bytes(&white_png).expect("extract white");
        let (wr, wg, wb) = parse_hex_rgb(&p2.primary).unwrap();
        let (_, _, wl) = rgb_to_hsl(wr, wg, wb);
        assert!(wl <= 0.36, "pure white cover must clamp dark enough for readable white lyrics");
    }
}
