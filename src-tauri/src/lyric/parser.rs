//! QRC 逐字歌词 XML 解包、毫秒级时间轴解析、普通 LRC 降级与翻译/罗马音对齐。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum LyricKind {
    Qrc,
    Lrc,
    Plain,
    Instrumental,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LyricWord {
    pub text: String,
    pub start_ms: u64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LyricLine {
    pub start_ms: u64,
    pub duration_ms: u64,
    pub text: String,
    pub words: Vec<LyricWord>,
    pub trans: Option<String>,
    pub roma: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricDocument {
    pub track_id: String,
    pub song_mid: Option<String>,
    pub kind: LyricKind,
    pub lines: Vec<LyricLine>,
    pub has_trans: bool,
    pub has_roma: bool,
    pub source_label: String,
}

/// 解析原文、翻译与罗马音三轨文本为统一的 `LyricDocument`
pub fn parse_lyric_document(
    track_id: &str,
    song_mid: Option<String>,
    raw_lyric: &str,
    raw_trans: Option<&str>,
    raw_roma: Option<&str>,
    source_label: &str,
) -> LyricDocument {
    let lyric_body = unwrap_qrc_xml(raw_lyric);

    let (kind, mut lines) = if let Some(qrc_lines) = parse_qrc_lines(&lyric_body) {
        (LyricKind::Qrc, qrc_lines)
    } else if let Some(lrc_lines) = parse_lrc_lines(&lyric_body) {
        (LyricKind::Lrc, lrc_lines)
    } else {
        let plain_lines = parse_plain_lines(&lyric_body);
        if plain_lines.is_empty() {
            (LyricKind::Plain, Vec::new())
        } else {
            (LyricKind::Plain, plain_lines)
        }
    };

    // 检测纯音乐提示
    let is_instrumental = lines.len() <= 3
        && lines.iter().any(|l| {
            l.text.contains("纯音乐")
                || l.text.contains("没有填词")
                || l.text.contains("暂无歌词")
        });

    let final_kind = if is_instrumental {
        LyricKind::Instrumental
    } else {
        kind
    };

    // 对齐翻译轨（±150ms 优先，最宽 ±250ms，自动忽略 `//` 占位无效行）
    let mut has_trans = false;
    if let Some(trans_raw) = raw_trans.filter(|s| !s.trim().is_empty()) {
        let trans_body = unwrap_qrc_xml(trans_raw);
        let trans_entries = parse_auxiliary_track(&trans_body);
        if align_auxiliary_lines(&mut lines, &trans_entries, true) {
            has_trans = true;
        }
    }

    // 对齐罗马音轨（支持 QRC 逐字罗马音与普通 LRC 罗马音）
    let mut has_roma = false;
    if let Some(roma_raw) = raw_roma.filter(|s| !s.trim().is_empty()) {
        let roma_body = unwrap_qrc_xml(roma_raw);
        let roma_entries = parse_auxiliary_track(&roma_body);
        if align_auxiliary_lines(&mut lines, &roma_entries, false) {
            has_roma = true;
        }
    }

    LyricDocument {
        track_id: track_id.to_string(),
        song_mid,
        kind: final_kind,
        lines,
        has_trans,
        has_roma,
        source_label: source_label.to_string(),
    }
}

/// 提取 `<Lyric_1 ... LyricContent="..."/>` 内部内容并反转义 XML 实体
pub fn unwrap_qrc_xml(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('\u{feff}');
    if let Some(attr_idx) = trimmed.find("LyricContent=") {
        let after_eq = &trimmed[attr_idx + "LyricContent=".len()..];
        let mut chars = after_eq.chars();
        if let Some(quote) = chars.next().filter(|c| *c == '"' || *c == '\'') {
            let rest = &after_eq[quote.len_utf8()..];
            if let Some(end_idx) = rest.find(quote) {
                return unescape_xml_entities(&rest[..end_idx]);
            }
        }
    }
    unescape_xml_entities(trimmed)
}

pub fn unescape_xml_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }

    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';') {
            let entity = &after_amp[..semi];
            let decoded: Option<String> = match entity {
                "apos" => Some("'".to_string()),
                "quot" => Some("\"".to_string()),
                "amp" => Some("&".to_string()),
                "lt" => Some("<".to_string()),
                "gt" => Some(">".to_string()),
                "nbsp" => Some(" ".to_string()),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                }
                _ if entity.starts_with('#') => entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                _ => None,
            };

            if let Some(rep) = decoded {
                out.push_str(&rep);
                rest = &after_amp[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

/// 解析 QRC `[start_ms,duration_ms]词(word_start,word_dur)...` 逐字行
fn parse_qrc_lines(content: &str) -> Option<Vec<LyricLine>> {
    let mut lines = Vec::new();
    let mut offset_ms: i64 = 0;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(off) = parse_offset_tag(line) {
            offset_ms = off;
            continue;
        }
        if !line.starts_with('[') {
            continue;
        }
        let Some(close_bracket) = line.find(']') else {
            continue;
        };
        let header = &line[1..close_bracket];
        let Some((start_str, dur_str)) = header.split_once(',') else {
            continue;
        };
        let (Ok(raw_start), Ok(duration_ms)) = (
            start_str.trim().parse::<i64>(),
            dur_str.trim().parse::<u64>(),
        ) else {
            continue;
        };

        let start_ms = (raw_start + offset_ms).max(0) as u64;
        let body = &line[close_bracket + 1..];
        let words = parse_qrc_words(body, offset_ms);

        let text = if !words.is_empty() {
            words.iter().map(|w| w.text.as_str()).collect::<String>()
        } else {
            body.trim().to_string()
        };

        let clean_text = text.trim();
        if clean_text.is_empty() || clean_text == "//" {
            continue;
        }

        lines.push(LyricLine {
            start_ms,
            duration_ms: duration_ms.max(120),
            text: text.clone(),
            words,
            trans: None,
            roma: None,
        });
    }

    if lines.is_empty() {
        return None;
    }

    lines.sort_by_key(|l| l.start_ms);
    Some(lines)
}

/// 解析行内逐字 token `文本(start_ms,duration_ms)`（兼容歌词正文内含普通括号）
fn parse_qrc_words(body: &str, offset_ms: i64) -> Vec<LyricWord> {
    let mut words = Vec::new();
    let bytes = body.as_bytes();
    let len = bytes.len();
    let mut text_start = 0usize;
    let mut i = 0usize;

    while i < len {
        if bytes[i] == b'(' {
            if let Some((word_start, word_dur, close_idx)) = try_parse_word_timing(body, i) {
                let token_text = &body[text_start..i];
                if !token_text.is_empty() {
                    words.push(LyricWord {
                        text: token_text.to_string(),
                        start_ms: (word_start + offset_ms).max(0) as u64,
                        duration_ms: word_dur.max(1),
                    });
                }
                i = close_idx + 1;
                text_start = i;
                continue;
            }
        }
        i += 1;
    }

    words
}

fn try_parse_word_timing(s: &str, open_paren: usize) -> Option<(i64, u64, usize)> {
    let rest = &s[open_paren + 1..];
    let close_rel = rest.find(')')?;
    let inside = &rest[..close_rel];
    let (a, b) = inside.split_once(',')?;
    if a.is_empty() || b.is_empty() {
        return None;
    }
    if !a.bytes().all(|ch| ch.is_ascii_digit() || ch == b'-')
        || !b.bytes().all(|ch| ch.is_ascii_digit())
    {
        return None;
    }
    let start_ms = a.parse::<i64>().ok()?;
    let dur_ms = b.parse::<u64>().ok()?;
    Some((start_ms, dur_ms, open_paren + 1 + close_rel))
}

/// 解析标准 LRC `[mm:ss.xx]` / `[mm:ss.xxx]` 歌词（支持单行多时间戳与 `[offset:]`）
fn parse_lrc_lines(content: &str) -> Option<Vec<LyricLine>> {
    let mut timed: Vec<(u64, String)> = Vec::new();
    let mut offset_ms: i64 = 0;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(off) = parse_offset_tag(line) {
            offset_ms = off;
            continue;
        }

        let mut rest = line;
        let mut timestamps = Vec::new();
        while rest.starts_with('[') {
            let Some(end) = rest.find(']') else {
                break;
            };
            let tag = &rest[1..end];
            if let Some(ms) = parse_lrc_timestamp(tag) {
                timestamps.push(ms);
                rest = &rest[end + 1..];
            } else {
                break;
            }
        }

        if timestamps.is_empty() {
            continue;
        }

        let text = rest.trim();
        if text.is_empty() || text == "//" {
            continue;
        }

        for ts in timestamps {
            let adjusted = (ts as i64 + offset_ms).max(0) as u64;
            timed.push((adjusted, text.to_string()));
        }
    }

    if timed.is_empty() {
        return None;
    }

    timed.sort_by_key(|(ts, _)| *ts);

    let mut lines = Vec::with_capacity(timed.len());
    for i in 0..timed.len() {
        let (start_ms, ref text) = timed[i];
        let next_start = timed
            .get(i + 1)
            .map(|(ts, _)| *ts)
            .unwrap_or(start_ms + 5_000);
        let duration_ms = next_start.saturating_sub(start_ms).clamp(400, 12_000);
        lines.push(LyricLine {
            start_ms,
            duration_ms,
            text: text.clone(),
            words: Vec::new(),
            trans: None,
            roma: None,
        });
    }

    Some(lines)
}

fn parse_plain_lines(content: &str) -> Vec<LyricLine> {
    content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('[') && *l != "//")
        .map(|l| LyricLine {
            start_ms: 0,
            duration_ms: 0,
            text: l.to_string(),
            words: Vec::new(),
            trans: None,
            roma: None,
        })
        .collect()
}

fn parse_auxiliary_track(content: &str) -> Vec<(u64, String)> {
    if let Some(qrc_lines) = parse_qrc_lines(content) {
        return qrc_lines
            .into_iter()
            .filter_map(|l| {
                let t = l.text.trim().to_string();
                if t.is_empty() || t == "//" {
                    None
                } else {
                    Some((l.start_ms, t))
                }
            })
            .collect();
    }

    if let Some(lrc_lines) = parse_lrc_lines(content) {
        return lrc_lines
            .into_iter()
            .filter_map(|l| {
                let t = l.text.trim().to_string();
                if t.is_empty() || t == "//" {
                    None
                } else {
                    Some((l.start_ms, t))
                }
            })
            .collect();
    }

    Vec::new()
}

/// 按起始时间容差（优先 ±150ms，其次 ±250ms）将翻译或罗马音对齐到原文行
fn align_auxiliary_lines(
    lines: &mut [LyricLine],
    aux: &[(u64, String)],
    is_trans: bool,
) -> bool {
    if lines.is_empty() || aux.is_empty() {
        return false;
    }

    let mut matched_any = false;
    for line in lines.iter_mut() {
        let mut best: Option<(u64, &str)> = None;
        for (aux_ms, aux_text) in aux {
            let diff = line.start_ms.abs_diff(*aux_ms);
            if diff <= 250 {
                match best {
                    None => best = Some((diff, aux_text.as_str())),
                    Some((prev_diff, _)) if diff < prev_diff => {
                        best = Some((diff, aux_text.as_str()));
                    }
                    _ => {}
                }
            }
        }

        if let Some((_, text)) = best {
            let clean = text.trim();
            if !clean.is_empty() && clean != "//" && !is_credit_noise_line(clean) {
                if is_trans {
                    line.trans = Some(clean.to_string());
                } else {
                    line.roma = Some(clean.to_string());
                }
                matched_any = true;
            }
        }
    }

    matched_any
}

fn is_credit_noise_line(text: &str) -> bool {
    text == "//" || text.starts_with("翻译：") && text.len() < 8
}

fn parse_offset_tag(line: &str) -> Option<i64> {
    let lower = line.to_ascii_lowercase();
    let rest = lower.strip_prefix("[offset:")?.strip_suffix(']')?;
    rest.trim().parse::<i64>().ok()
}

fn parse_lrc_timestamp(tag: &str) -> Option<u64> {
    let (min_str, sec_part) = tag.trim().split_once(':')?;
    let minutes: u64 = min_str.trim().parse().ok()?;
    let (sec_str, frac_str) = match sec_part.split_once('.').or_else(|| sec_part.split_once(':')) {
        Some((s, f)) => (s.trim(), Some(f.trim())),
        None => (sec_part.trim(), None),
    };
    let seconds: u64 = sec_str.parse().ok()?;
    let millis: u64 = match frac_str {
        None | Some("") => 0,
        Some(f) if f.len() == 1 => f.parse::<u64>().ok()? * 100,
        Some(f) if f.len() == 2 => f.parse::<u64>().ok()? * 10,
        Some(f) => f[..3].parse::<u64>().ok()?,
    };
    Some(minutes * 60_000 + seconds * 1_000 + millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_qrc_xml_and_parses_word_timings_with_trans_and_roma() {
        let qrc_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<QrcInfos>
  <LyricInfo LyricCount="1">
    <Lyric_1 LyricType="1" LyricContent="[0,2000]I&apos;m(0,500) (500,100)fine(600,1400)
[2200,1800]微(2200,900)风(3100,900)"/>
  </LyricInfo>
</QrcInfos>"#;

        let trans_lrc = "[00:00.05]我很好\n[00:02.20]//";
        let roma_qrc = "[2200,1800]wei (2200,900)feng(3100,900)";

        let doc = parse_lyric_document(
            "qq-test",
            Some("testmid".into()),
            qrc_xml,
            Some(trans_lrc),
            Some(roma_qrc),
            "QRC",
        );

        assert_eq!(doc.kind, LyricKind::Qrc);
        assert_eq!(doc.lines.len(), 2);
        assert_eq!(doc.lines[0].text, "I'm fine");
        assert_eq!(doc.lines[0].words.len(), 3);
        assert_eq!(doc.lines[0].words[0].text, "I'm");
        assert_eq!(doc.lines[0].words[0].start_ms, 0);
        assert_eq!(doc.lines[0].words[0].duration_ms, 500);
        assert_eq!(doc.lines[0].trans.as_deref(), Some("我很好"));
        // `//` 占位翻译必须被过滤
        assert_eq!(doc.lines[1].trans, None);
        assert_eq!(doc.lines[1].roma.as_deref(), Some("wei feng"));
        assert!(doc.has_trans);
        assert!(doc.has_roma);
    }

    #[test]
    fn falls_back_to_standard_lrc_and_handles_multi_timestamps() {
        let lrc = "[ti:晴天]\n[00:10.00][01:00.50]刮风这天\n[00:14.20]我试过握着你手";
        let doc = parse_lyric_document("local-1", None, lrc, None, None, "LRC");
        assert_eq!(doc.kind, LyricKind::Lrc);
        assert_eq!(doc.lines.len(), 3);
        assert_eq!(doc.lines[0].start_ms, 10_000);
        assert_eq!(doc.lines[1].start_ms, 14_200);
        assert_eq!(doc.lines[2].start_ms, 60_500);
        assert_eq!(doc.lines[2].text, "刮风这天");
    }
}
