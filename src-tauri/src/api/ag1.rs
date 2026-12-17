//! QQ 音乐 `musics.fcg?encoding=ag-1` 协议编解码模块（MIT，参考 `jixunmoe/qmweb-sign` `ag1_cipher.py`）。
//!
//! 关键实现规范：
//! - 请求体 `encode_ag1_request`：使用固定 16 字节密钥与随机 12 字节 nonce 执行 AES-128-GCM 加密，
//!   按 `nonce || ciphertext || tag` 拼接并 Base64 编码（无 AAD）；
//! - 响应体 `decode_ag1_response`：按 21 字节固定密钥对响应二进制字节执行循环 XOR 解码；
//! - 响应转字符串必须使用 `String::from_utf8_lossy` 容错 QQ 音乐写接口偶发混入的非规范 UTF-8 字节，
//!   避免把云端已生效的红心操作误判为解析失败。

use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng};
use aes_gcm::Aes128Gcm;
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};

const AG1_REQUEST_KEY: [u8; 16] = [
    0xbd, 0x30, 0x5f, 0x10, 0xd0, 0xff, 0x74, 0xb6, 0xef, 0x54, 0xda, 0xb8, 0x35, 0xb5, 0xe1, 0xcf,
];

const AG1_RESPONSE_KEY: [u8; 21] = [
    0x7a, 0x3f, 0x8c, 0x1d, 0x5e, 0x9b, 0x2f, 0x0a, 0x6c, 0x4d, 0x7e, 0x8b, 0x1f, 0x3a, 0x5c, 0x9d,
    0x0e, 0x2b, 0x6f, 0x4a, 0x81,
];

/// 使用随机 12 字节 nonce 对明文 JSON 字节执行 AES-128-GCM 加密，按 `nonce || ciphertext || tag` 拼接并 Base64 编码
pub fn encode_ag1_request(plaintext: &[u8]) -> Result<String, String> {
    let cipher = Aes128Gcm::new_from_slice(&AG1_REQUEST_KEY)
        .map_err(|e| format!("初始化 AG1 AES-128-GCM 密钥失败: {e}"))?;
    let nonce = Aes128Gcm::generate_nonce(&mut OsRng);
    let ciphertext_with_tag = cipher
        .encrypt(&nonce, plaintext)
        .map_err(|e| format!("AG1 请求加密失败: {e}"))?;

    let mut combined = Vec::with_capacity(nonce.len() + ciphertext_with_tag.len());
    combined.extend_from_slice(nonce.as_slice());
    combined.extend_from_slice(&ciphertext_with_tag);
    Ok(BASE64_STANDARD.encode(&combined))
}

/// 按 `qmweb-sign` 21 字节循环 XOR 规则解码 `ag-1` 响应，并以 `from_utf8_lossy` 安全转字符串
pub fn decode_ag1_response(raw_bytes: &[u8]) -> String {
    let decoded: Vec<u8> = raw_bytes
        .iter()
        .enumerate()
        .map(|(i, &b)| b ^ AG1_RESPONSE_KEY[i % AG1_RESPONSE_KEY.len()])
        .collect();
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes_gcm::Nonce;
    use serde_json::{json, Value};

    fn decode_ag1_request_for_test(encoded_b64: &str) -> Vec<u8> {
        let raw = BASE64_STANDARD
            .decode(encoded_b64)
            .expect("valid base64 output");
        assert!(raw.len() >= 12 + 16, "must contain 12-byte nonce + 16-byte tag");
        let (nonce_bytes, ct) = raw.split_at(12);
        let cipher = Aes128Gcm::new_from_slice(&AG1_REQUEST_KEY).expect("valid key");
        let nonce = Nonce::from_slice(nonce_bytes);
        cipher.decrypt(nonce, ct).expect("valid aes-128-gcm roundtrip")
    }

    fn encode_ag1_response_for_test(plain_bytes: &[u8]) -> Vec<u8> {
        plain_bytes
            .iter()
            .enumerate()
            .map(|(i, &b)| b ^ AG1_RESPONSE_KEY[i % AG1_RESPONSE_KEY.len()])
            .collect()
    }

    #[test]
    fn ag1_request_aes128_gcm_roundtrip_and_random_nonce() {
        let sample = r#"{"comm":{"ct":24},"req_0":{"module":"music.musicasset.PlaylistDetailWrite","method":"AddSonglist","param":{"dirId":201,"v_songInfo":[{"songId":97773,"songType":0}]}}}"#;

        let enc1 = encode_ag1_request(sample.as_bytes()).expect("encode 1");
        let enc2 = encode_ag1_request(sample.as_bytes()).expect("encode 2");
        assert_ne!(enc1, enc2, "random 12-byte nonce should produce distinct ciphertexts");

        let dec1 = decode_ag1_request_for_test(&enc1);
        let dec2 = decode_ag1_request_for_test(&enc2);
        assert_eq!(dec1, sample.as_bytes());
        assert_eq!(dec2, sample.as_bytes());
    }

    #[test]
    fn ag1_response_cyclic_xor_roundtrip_and_lossy_utf8_json_recovery() {
        // 1. 常规中文 JSON 往返（长度超过 21 字节以验证循环 XOR 周期）
        let payload = json!({
            "code": 0,
            "req_0": {
                "code": 0,
                "data": {
                    "retCode": 0,
                    "msg": "操作成功 · 我喜欢同步完成"
                }
            }
        });
        let raw_json = serde_json::to_string(&payload).expect("serialize");
        let wire = encode_ag1_response_for_test(raw_json.as_bytes());
        let decoded = decode_ag1_response(&wire);
        let parsed: Value = serde_json::from_str(&decoded).expect("parse decoded json");
        assert_eq!(parsed, payload);

        // 2. 混入不规范 UTF-8 字节（0xFF）时，from_utf8_lossy 替换后仍能合法解析 JSON
        let mut malformed = br#"{"code":0,"req_0":{"code":0,"data":{"retCode":0,"msg":"ok"#.to_vec();
        malformed.push(0xFF);
        malformed.extend_from_slice(br#""}}}"#);
        let wire_malformed = encode_ag1_response_for_test(&malformed);
        let decoded_malformed = decode_ag1_response(&wire_malformed);
        let parsed_malformed: Value =
            serde_json::from_str(&decoded_malformed).expect("lossy utf8 json should parse");
        assert_eq!(parsed_malformed.pointer("/code").and_then(Value::as_i64), Some(0));
        assert_eq!(
            parsed_malformed
                .pointer("/req_0/data/retCode")
                .and_then(Value::as_i64),
            Some(0)
        );
    }
}
