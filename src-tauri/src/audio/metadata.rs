//! 基于 `lofty` 的本地音频元数据、音频规格与内嵌封面解析模块。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::PictureType;
use lofty::probe::Probe;
use lofty::tag::Accessor;
use walkdir::WalkDir;

use crate::audio::source::{is_proprietary_encrypted_extension, is_supported_audio_extension};
use crate::core::state::{QualityLevel, TrackSourceKind, TrackSummary};

/// 单张内嵌封面最大允许直接转为 Data URL 的字节上限（1.5MB），避免超大封面阻塞 IPC
const MAX_INLINE_COVER_BYTES: usize = 1_500_000;

const ACCENT_PALETTE: &[(&str, &str)] = &[
    ("#28b779", "#0f766e"),
    ("#3b76a8", "#224669"),
    ("#0d9488", "#115e59"),
    ("#6d5cae", "#3d336b"),
    ("#2b82a6", "#1b5570"),
    ("#b57c47", "#6f4926"),
];

pub struct ParsedLocalTrack {
    pub summary: TrackSummary,
    pub path: PathBuf,
    /// 从标准 `REPLAYGAIN_TRACK_GAIN` / `R128_TRACK_GAIN` 标签解析得到的 `(integrated_lufs, sample_peak)`
    pub tag_loudness: Option<(f32, f32)>,
}

#[derive(Debug, Default)]
pub struct ImportScanSummary {
    pub supported_files: Vec<PathBuf>,
    pub skipped_encrypted_count: usize,
    pub skipped_encrypted_exts: Vec<String>,
}

/// 扫描拖放或选择的一组文件/文件夹，区分标准开放音频与专有加密格式（如 .mflac / .mgg）
pub fn scan_import_paths(paths: &[PathBuf]) -> ImportScanSummary {
    let mut supported = Vec::new();
    let mut encrypted_count = 0usize;
    let mut encrypted_exts = BTreeSet::new();

    let mut inspect_file = |file_path: PathBuf| {
        if is_supported_audio_extension(&file_path) {
            supported.push(file_path);
        } else if let Some(ext) = is_proprietary_encrypted_extension(&file_path) {
            encrypted_count += 1;
            encrypted_exts.insert(ext);
        }
    };

    for root in paths {
        if root.is_file() {
            inspect_file(root.clone());
        } else if root.is_dir() {
            for entry in WalkDir::new(root)
                .follow_links(false)
                .into_iter()
                .filter_map(|e| e.ok())
            {
                if entry.file_type().is_file() {
                    inspect_file(entry.into_path());
                }
            }
        }
    }

    supported.sort();
    supported.dedup();

    ImportScanSummary {
        supported_files: supported,
        skipped_encrypted_count: encrypted_count,
        skipped_encrypted_exts: encrypted_exts.into_iter().collect(),
    }
}

pub fn scan_audio_folder(dir: &Path) -> Vec<PathBuf> {
    scan_import_paths(&[dir.to_path_buf()]).supported_files
}

pub fn parse_local_track(path: &Path) -> Result<ParsedLocalTrack, String> {
    if !path.is_file() {
        return Err(format!("音频文件不存在: {}", path.display()));
    }

    let fallback_title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("未命名曲目")
        .to_string();

    let ext_upper = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("AUDIO")
        .to_ascii_uppercase();

    let tagged_result = Probe::open(path)
        .map_err(|e| format!("无法读取 {}: {e}", path.display()))?
        .read();

    let (
        title,
        artist,
        album,
        duration_ms,
        sample_rate,
        bit_depth,
        bitrate_kbps,
        cover_data_url,
        tag_loudness,
    ) =
        match tagged_result {
            Ok(tagged) => {
                let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
                let title = tag
                    .and_then(|t| t.title().map(|v| v.trim().to_string()))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| fallback_title.clone());
                let artist = tag
                    .and_then(|t| t.artist().map(|v| v.trim().to_string()))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "未知歌手".to_string());
                let album = tag
                    .and_then(|t| t.album().map(|v| v.trim().to_string()))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "本地音乐".to_string());

                let props = tagged.properties();
                let duration_ms = props.duration().as_millis() as u64;
                let sample_rate = props.sample_rate();
                let bit_depth = props.bit_depth();
                let bitrate_kbps = props.audio_bitrate().or_else(|| props.overall_bitrate());

                let cover_data_url = tag.and_then(|t| {
                    let pic = t
                        .get_picture_type(PictureType::CoverFront)
                        .or_else(|| t.pictures().first())?;
                    if pic.data().is_empty() || pic.data().len() > MAX_INLINE_COVER_BYTES {
                        return None;
                    }
                    let mime = pic
                        .mime_type()
                        .map(|m| m.as_str())
                        .unwrap_or("image/jpeg");
                    let encoded = BASE64_STANDARD.encode(pic.data());
                    Some(format!("data:{mime};base64,{encoded}"))
                });

                let tag_loudness = extract_replaygain_loudness(&tagged);

                (
                    title,
                    artist,
                    album,
                    duration_ms,
                    sample_rate,
                    bit_depth,
                    bitrate_kbps,
                    cover_data_url,
                    tag_loudness,
                )
            }
            Err(_) => (
                fallback_title,
                "未知歌手".to_string(),
                "本地音乐".to_string(),
                0,
                None,
                None,
                None,
                None,
                None,
            ),
        };

    let quality_tag = infer_quality_level(&ext_upper, sample_rate, bit_depth, bitrate_kbps);
    let format_spec = format_audio_spec(&ext_upper, sample_rate, bit_depth, bitrate_kbps);

    let normalized_path = path.to_string_lossy().to_string();
    let track_id = format!("local-{:016x}", fnv1a_64(normalized_path.as_bytes()));
    let (accent_a, accent_b) =
        ACCENT_PALETTE[(fnv1a_64(title.as_bytes()) as usize) % ACCENT_PALETTE.len()];

    Ok(ParsedLocalTrack {
        summary: TrackSummary {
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
            file_path: Some(normalized_path),
            format_spec: Some(format_spec),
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
        },
        path: path.to_path_buf(),
        tag_loudness,
    })
}

/// 解析标准 `REPLAYGAIN_TRACK_GAIN` / `REPLAYGAIN_TRACK_PEAK` 或 `R128_TRACK_GAIN` 标签，
/// 换算为统一 EBU R128 `(integrated_lufs, sample_peak)`（ReplayGain 2.0 基准 -18 LUFS，R128 基准 -23 LUFS）。
fn extract_replaygain_loudness(tagged: &lofty::file::TaggedFile) -> Option<(f32, f32)> {
    let mut rg_gain_db: Option<f32> = None;
    let mut rg_peak: Option<f32> = None;
    let mut r128_gain_db: Option<f32> = None;

    for tag in tagged.tags() {
        for item in tag.items() {
            let Some(val_str) = item.value().text() else {
                continue;
            };
            let key_upper = match item.key() {
                lofty::tag::ItemKey::ReplayGainTrackGain => "REPLAYGAIN_TRACK_GAIN".to_string(),
                lofty::tag::ItemKey::ReplayGainTrackPeak => "REPLAYGAIN_TRACK_PEAK".to_string(),
                lofty::tag::ItemKey::Unknown(k) => k.trim().to_ascii_uppercase(),
                _ => continue,
            };

            if key_upper == "REPLAYGAIN_TRACK_GAIN" && rg_gain_db.is_none() {
                rg_gain_db = parse_gain_db_str(val_str);
            } else if key_upper == "REPLAYGAIN_TRACK_PEAK" && rg_peak.is_none() {
                rg_peak = val_str
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .map(|v| v.clamp(0.01, 4.0));
            } else if key_upper == "R128_TRACK_GAIN" && r128_gain_db.is_none() {
                if let Ok(q78) = val_str.trim().parse::<i32>() {
                    r128_gain_db = Some(q78 as f32 / 256.0);
                }
            }
        }
    }

    let peak = rg_peak.unwrap_or(1.0);
    if let Some(gain_db) = rg_gain_db {
        let lufs = (-18.0 - gain_db).clamp(-60.0, 0.0);
        return Some((lufs, peak));
    }
    if let Some(gain_db) = r128_gain_db {
        let lufs = (-23.0 - gain_db).clamp(-60.0, 0.0);
        return Some((lufs, peak));
    }
    None
}

fn parse_gain_db_str(raw: &str) -> Option<f32> {
    let cleaned = raw
        .trim()
        .trim_end_matches("dB")
        .trim_end_matches("db")
        .trim_end_matches("DB")
        .trim();
    cleaned.parse::<f32>().ok().filter(|v| v.is_finite())
}

fn infer_quality_level(
    ext_upper: &str,
    sample_rate: Option<u32>,
    bit_depth: Option<u8>,
    bitrate_kbps: Option<u32>,
) -> QualityLevel {
    let is_lossless = matches!(ext_upper, "FLAC" | "WAV" | "ALAC");
    if is_lossless {
        if sample_rate.unwrap_or(44_100) > 48_000 || bit_depth.unwrap_or(16) >= 24 {
            QualityLevel::HiRes
        } else {
            QualityLevel::Sq
        }
    } else if bitrate_kbps.unwrap_or(0) >= 256 || matches!(ext_upper, "M4A" | "AAC") {
        QualityLevel::Hq
    } else {
        QualityLevel::Standard
    }
}

fn format_audio_spec(
    ext_upper: &str,
    sample_rate: Option<u32>,
    bit_depth: Option<u8>,
    bitrate_kbps: Option<u32>,
) -> String {
    let mut parts = vec![ext_upper.to_string()];

    if let Some(sr) = sample_rate {
        if sr % 1000 == 0 {
            parts.push(format!("{}kHz", sr / 1000));
        } else {
            parts.push(format!("{:.1}kHz", sr as f64 / 1000.0));
        }
    }

    if let Some(bd) = bit_depth {
        if bd > 0 {
            parts.push(format!("{bd}bit"));
        }
    } else if let Some(br) = bitrate_kbps {
        if br > 0 {
            parts.push(format!("{br}kbps"));
        }
    }

    parts.join(" · ")
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}
