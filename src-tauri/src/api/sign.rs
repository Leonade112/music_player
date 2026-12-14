//! QQ 音乐官方 `musicu.fcg` 请求 `zzc_sign` 签名算法（纯 Rust 实现）。
//!
//! 流程：
//! 1. 对原始 JSON 请求体字符串计算 SHA-1（20 字节 / 40 位大写十六进制）；
//! 2. 按固定索引表提取 `part1`（跳过越界索引 40，共 7 位）与 `part2`（8 位）；
//! 3. 将 SHA-1 20 字节与固定扰动表 `SCRAMBLE_VALUES` 逐字节异或后做标准 Base64 编码，
//!    并剔除 `/`、`+`、`=` 字符得到 `part3`；
//! 4. 拼接 `"zzc" + part1 + part3 + part2` 并统一转为 ASCII 小写。

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use sha1::{Digest, Sha1};

const PART_1_INDEXES: [usize; 8] = [23, 14, 6, 36, 16, 40, 7, 19];
const PART_2_INDEXES: [usize; 8] = [16, 1, 32, 12, 19, 27, 8, 5];
const SCRAMBLE_VALUES: [u8; 20] = [
    89, 39, 179, 150, 218, 82, 58, 252, 177, 52, 186, 123, 120, 64, 242, 133, 143, 161, 121, 179,
];

pub fn zzc_sign(payload: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(payload.as_bytes());
    let digest = hasher.finalize();

    let mut hex_upper = String::with_capacity(40);
    for byte in digest.iter() {
        use std::fmt::Write as _;
        let _ = write!(hex_upper, "{byte:02X}");
    }
    let hex_bytes = hex_upper.as_bytes();

    let mut part1 = String::with_capacity(8);
    for idx in PART_1_INDEXES {
        if idx < hex_bytes.len() {
            part1.push(hex_bytes[idx] as char);
        }
    }

    let mut part2 = String::with_capacity(8);
    for idx in PART_2_INDEXES {
        if idx < hex_bytes.len() {
            part2.push(hex_bytes[idx] as char);
        }
    }

    let mut scrambled = [0u8; 20];
    for i in 0..20 {
        scrambled[i] = SCRAMBLE_VALUES[i] ^ digest[i];
    }

    let b64_raw = BASE64_STANDARD.encode(scrambled);
    let part3: String = b64_raw
        .chars()
        .filter(|&c| c != '/' && c != '+' && c != '=')
        .collect();

    format!("zzc{part1}{part3}{part2}").to_ascii_lowercase()
}

/// 腾讯 `ptlogin2` / `graph.qq.com` 通用的 Hash33 令牌算法（用于 `ptqrtoken` 与 `g_tk`）
pub fn hash33(input: &str, init: i64) -> i64 {
    let mut hash = init;
    for b in input.bytes() {
        hash = hash.wrapping_add(hash << 5).wrapping_add(i64::from(b));
    }
    hash & 0x7fff_ffff
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zzc_sign_format_and_determinism() {
        let sig1 = zzc_sign("{}");
        let sig2 = zzc_sign("{}");

        assert_eq!(sig1, sig2, "签名输出必须严格确定");
        assert!(sig1.starts_with("zzc"), "签名必须以 zzc 开头");
        assert!(
            sig1.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()),
            "签名字符集必须仅为小写字母与数字，实际值: {sig1}"
        );
        // 3 ("zzc") + 7 (part1) + ~24..27 (base64 stripped) + 8 (part2) >= 35
        assert!(sig1.len() >= 35 && sig1.len() <= 50);
    }

    #[test]
    fn zzc_sign_handles_empty_and_utf8_chinese_json() {
        let empty_sig = zzc_sign("");
        let zh_payload = r#"{"comm":{"ct":11},"req":{"param":{"query":"晴天 · 周杰伦"}}}"#;
        let zh_sig_a = zzc_sign(zh_payload);
        let zh_sig_b = zzc_sign(zh_payload);

        assert!(empty_sig.starts_with("zzc"));
        assert!(zh_sig_a.starts_with("zzc"));
        assert_eq!(zh_sig_a, zh_sig_b);
        assert_ne!(empty_sig, zh_sig_a);
        assert!(
            zh_sig_a
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()),
            "中文 JSON 负载签名不得含非法字符"
        );
    }

    #[test]
    fn hash33_known_behavior() {
        assert_eq!(hash33("", 5381), 5381);
        assert_eq!(hash33("test_key", 0), hash33("test_key", 0));
        assert!(hash33("sample_qrsig_value", 0) >= 0);
    }
}
