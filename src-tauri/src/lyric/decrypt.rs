//! 纯 Rust QQ 音乐 QRC 自定义 3DES-EDE ECB 解密与 zlib 解压引擎。
//!
//! 关键说明（严禁替换为标准 FIPS DES crate）：
//! - QQ 音乐 QRC 沿用了历史版本 DES 实现的 4 处特定差异：
//!   1. `BITNUM` 与 `InvIP` 在每 32-bit 字内按小端字节序翻转索引；
//!   2. `SBOX2[23]` 为 `15`（标准 FIPS 为 `14`）；
//!   3. `SBOX4[53]` 为 `10`（标准 FIPS 为 `1`）；
//!   4. `des_key_setup` 对右半密钥 `D` 使用 `key_compression[j] - 27`（标准为 `- 28`）。
//! - 本模块严格位级复现上述行为，支持 8 字节分块 3DES-EDE 解密与 `flate2::read::ZlibDecoder` 解压，
//!   并对明文 XML/LRC 与普通 Base64 文本提供自动识别回退。

use std::io::Read;

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use flate2::read::ZlibDecoder;

/// QQ 音乐 QRC 官方固定 24 字节 3DES 密钥
pub const QRC_DES_KEY: &[u8; 24] = b"!@#)(*$%123ZXC!@!@#)(NHL";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesMode {
    Encrypt,
    Decrypt,
}

type DesSchedule = [[u8; 6]; 16];
type TripleDesSchedule = [DesSchedule; 3];

const SBOX1: [u8; 64] = [
    14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7,
    0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8,
    4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0,
    15, 12, 8, 2, 4, 9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13,
];

// 注意：索引 23（第 2 行第 8 列）为 QQ 音乐特有的 15（标准 DES 为 14）
const SBOX2: [u8; 64] = [
    15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10,
    3, 13, 4, 7, 15, 2, 8, 15, 12, 0, 1, 10, 6, 9, 11, 5,
    0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15,
    13, 8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9,
];

const SBOX3: [u8; 64] = [
    10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8,
    13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1,
    13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7,
    1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12,
];

// 注意：索引 53（第 4 行第 6 列）为 QQ 音乐特有的 10（标准 DES 为 1）
const SBOX4: [u8; 64] = [
    7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15,
    13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9,
    10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4,
    3, 15, 0, 6, 10, 10, 13, 8, 9, 4, 5, 11, 12, 7, 2, 14,
];

const SBOX5: [u8; 64] = [
    2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9,
    14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6,
    4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14,
    11, 8, 12, 7, 1, 14, 2, 13, 6, 15, 0, 9, 10, 4, 5, 3,
];

const SBOX6: [u8; 64] = [
    12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11,
    10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8,
    9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6,
    4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13,
];

const SBOX7: [u8; 64] = [
    4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1,
    13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6,
    1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2,
    6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12,
];

const SBOX8: [u8; 64] = [
    13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7,
    1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2,
    7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8,
    2, 1, 14, 7, 4, 10, 8, 13, 15, 12, 9, 0, 3, 5, 6, 11,
];

#[inline]
fn bitnum(a: &[u8], b: usize, c: u32) -> u32 {
    let idx = (b / 32) * 4 + 3 - ((b % 32) / 8);
    (((a[idx] >> (7 - (b % 8))) & 0x01) as u32) << c
}

#[inline]
fn bitnum_intr(a: u32, b: u32, c: u32) -> u32 {
    ((a >> (31 - b)) & 0x0000_0001) << c
}

#[inline]
fn bitnum_intl(a: u32, b: u32, c: u32) -> u32 {
    ((a << b) & 0x8000_0000) >> c
}

#[inline]
fn sbox_bit(a: u8) -> usize {
    ((a & 0x20) | ((a & 0x1f) >> 1) | ((a & 0x01) << 4)) as usize
}

fn ip(input: &[u8; 8]) -> [u32; 2] {
    let s0 = bitnum(input, 57, 31)
        | bitnum(input, 49, 30)
        | bitnum(input, 41, 29)
        | bitnum(input, 33, 28)
        | bitnum(input, 25, 27)
        | bitnum(input, 17, 26)
        | bitnum(input, 9, 25)
        | bitnum(input, 1, 24)
        | bitnum(input, 59, 23)
        | bitnum(input, 51, 22)
        | bitnum(input, 43, 21)
        | bitnum(input, 35, 20)
        | bitnum(input, 27, 19)
        | bitnum(input, 19, 18)
        | bitnum(input, 11, 17)
        | bitnum(input, 3, 16)
        | bitnum(input, 61, 15)
        | bitnum(input, 53, 14)
        | bitnum(input, 45, 13)
        | bitnum(input, 37, 12)
        | bitnum(input, 29, 11)
        | bitnum(input, 21, 10)
        | bitnum(input, 13, 9)
        | bitnum(input, 5, 8)
        | bitnum(input, 63, 7)
        | bitnum(input, 55, 6)
        | bitnum(input, 47, 5)
        | bitnum(input, 39, 4)
        | bitnum(input, 31, 3)
        | bitnum(input, 23, 2)
        | bitnum(input, 15, 1)
        | bitnum(input, 7, 0);

    let s1 = bitnum(input, 56, 31)
        | bitnum(input, 48, 30)
        | bitnum(input, 40, 29)
        | bitnum(input, 32, 28)
        | bitnum(input, 24, 27)
        | bitnum(input, 16, 26)
        | bitnum(input, 8, 25)
        | bitnum(input, 0, 24)
        | bitnum(input, 58, 23)
        | bitnum(input, 50, 22)
        | bitnum(input, 42, 21)
        | bitnum(input, 34, 20)
        | bitnum(input, 26, 19)
        | bitnum(input, 18, 18)
        | bitnum(input, 10, 17)
        | bitnum(input, 2, 16)
        | bitnum(input, 60, 15)
        | bitnum(input, 52, 14)
        | bitnum(input, 44, 13)
        | bitnum(input, 36, 12)
        | bitnum(input, 28, 11)
        | bitnum(input, 20, 10)
        | bitnum(input, 12, 9)
        | bitnum(input, 4, 8)
        | bitnum(input, 62, 7)
        | bitnum(input, 54, 6)
        | bitnum(input, 46, 5)
        | bitnum(input, 38, 4)
        | bitnum(input, 30, 3)
        | bitnum(input, 22, 2)
        | bitnum(input, 14, 1)
        | bitnum(input, 6, 0);

    [s0, s1]
}

fn inv_ip(state: [u32; 2]) -> [u8; 8] {
    let mut out = [0u8; 8];

    out[3] = (bitnum_intr(state[1], 7, 7)
        | bitnum_intr(state[0], 7, 6)
        | bitnum_intr(state[1], 15, 5)
        | bitnum_intr(state[0], 15, 4)
        | bitnum_intr(state[1], 23, 3)
        | bitnum_intr(state[0], 23, 2)
        | bitnum_intr(state[1], 31, 1)
        | bitnum_intr(state[0], 31, 0)) as u8;

    out[2] = (bitnum_intr(state[1], 6, 7)
        | bitnum_intr(state[0], 6, 6)
        | bitnum_intr(state[1], 14, 5)
        | bitnum_intr(state[0], 14, 4)
        | bitnum_intr(state[1], 22, 3)
        | bitnum_intr(state[0], 22, 2)
        | bitnum_intr(state[1], 30, 1)
        | bitnum_intr(state[0], 30, 0)) as u8;

    out[1] = (bitnum_intr(state[1], 5, 7)
        | bitnum_intr(state[0], 5, 6)
        | bitnum_intr(state[1], 13, 5)
        | bitnum_intr(state[0], 13, 4)
        | bitnum_intr(state[1], 21, 3)
        | bitnum_intr(state[0], 21, 2)
        | bitnum_intr(state[1], 29, 1)
        | bitnum_intr(state[0], 29, 0)) as u8;

    out[0] = (bitnum_intr(state[1], 4, 7)
        | bitnum_intr(state[0], 4, 6)
        | bitnum_intr(state[1], 12, 5)
        | bitnum_intr(state[0], 12, 4)
        | bitnum_intr(state[1], 20, 3)
        | bitnum_intr(state[0], 20, 2)
        | bitnum_intr(state[1], 28, 1)
        | bitnum_intr(state[0], 28, 0)) as u8;

    out[7] = (bitnum_intr(state[1], 3, 7)
        | bitnum_intr(state[0], 3, 6)
        | bitnum_intr(state[1], 11, 5)
        | bitnum_intr(state[0], 11, 4)
        | bitnum_intr(state[1], 19, 3)
        | bitnum_intr(state[0], 19, 2)
        | bitnum_intr(state[1], 27, 1)
        | bitnum_intr(state[0], 27, 0)) as u8;

    out[6] = (bitnum_intr(state[1], 2, 7)
        | bitnum_intr(state[0], 2, 6)
        | bitnum_intr(state[1], 10, 5)
        | bitnum_intr(state[0], 10, 4)
        | bitnum_intr(state[1], 18, 3)
        | bitnum_intr(state[0], 18, 2)
        | bitnum_intr(state[1], 26, 1)
        | bitnum_intr(state[0], 26, 0)) as u8;

    out[5] = (bitnum_intr(state[1], 1, 7)
        | bitnum_intr(state[0], 1, 6)
        | bitnum_intr(state[1], 9, 5)
        | bitnum_intr(state[0], 9, 4)
        | bitnum_intr(state[1], 17, 3)
        | bitnum_intr(state[0], 17, 2)
        | bitnum_intr(state[1], 25, 1)
        | bitnum_intr(state[0], 25, 0)) as u8;

    out[4] = (bitnum_intr(state[1], 0, 7)
        | bitnum_intr(state[0], 0, 6)
        | bitnum_intr(state[1], 8, 5)
        | bitnum_intr(state[0], 8, 4)
        | bitnum_intr(state[1], 16, 3)
        | bitnum_intr(state[0], 16, 2)
        | bitnum_intr(state[1], 24, 1)
        | bitnum_intr(state[0], 24, 0)) as u8;

    out
}

fn feistel_f(state: u32, key: &[u8; 6]) -> u32 {
    let t1 = bitnum_intl(state, 31, 0)
        | ((state & 0xf000_0000) >> 1)
        | bitnum_intl(state, 4, 5)
        | bitnum_intl(state, 3, 6)
        | ((state & 0x0f00_0000) >> 3)
        | bitnum_intl(state, 8, 11)
        | bitnum_intl(state, 7, 12)
        | ((state & 0x00f0_0000) >> 5)
        | bitnum_intl(state, 12, 17)
        | bitnum_intl(state, 11, 18)
        | ((state & 0x000f_0000) >> 7)
        | bitnum_intl(state, 16, 23);

    let t2 = bitnum_intl(state, 15, 0)
        | ((state & 0x0000_f000) << 15)
        | bitnum_intl(state, 20, 5)
        | bitnum_intl(state, 19, 6)
        | ((state & 0x0000_0f00) << 13)
        | bitnum_intl(state, 24, 11)
        | bitnum_intl(state, 23, 12)
        | ((state & 0x0000_00f0) << 11)
        | bitnum_intl(state, 28, 17)
        | bitnum_intl(state, 27, 18)
        | ((state & 0x0000_000f) << 9)
        | bitnum_intl(state, 0, 23);

    let l0 = ((t1 >> 24) as u8) ^ key[0];
    let l1 = ((t1 >> 16) as u8) ^ key[1];
    let l2 = ((t1 >> 8) as u8) ^ key[2];
    let l3 = ((t2 >> 24) as u8) ^ key[3];
    let l4 = ((t2 >> 16) as u8) ^ key[4];
    let l5 = ((t2 >> 8) as u8) ^ key[5];

    let s = ((SBOX1[sbox_bit(l0 >> 2)] as u32) << 28)
        | ((SBOX2[sbox_bit(((l0 & 0x03) << 4) | (l1 >> 4))] as u32) << 24)
        | ((SBOX3[sbox_bit(((l1 & 0x0f) << 2) | (l2 >> 6))] as u32) << 20)
        | ((SBOX4[sbox_bit(l2 & 0x3f)] as u32) << 16)
        | ((SBOX5[sbox_bit(l3 >> 2)] as u32) << 12)
        | ((SBOX6[sbox_bit(((l3 & 0x03) << 4) | (l4 >> 4))] as u32) << 8)
        | ((SBOX7[sbox_bit(((l4 & 0x0f) << 2) | (l5 >> 6))] as u32) << 4)
        | (SBOX8[sbox_bit(l5 & 0x3f)] as u32);

    bitnum_intl(s, 15, 0)
        | bitnum_intl(s, 6, 1)
        | bitnum_intl(s, 19, 2)
        | bitnum_intl(s, 20, 3)
        | bitnum_intl(s, 28, 4)
        | bitnum_intl(s, 11, 5)
        | bitnum_intl(s, 27, 6)
        | bitnum_intl(s, 16, 7)
        | bitnum_intl(s, 0, 8)
        | bitnum_intl(s, 14, 9)
        | bitnum_intl(s, 22, 10)
        | bitnum_intl(s, 25, 11)
        | bitnum_intl(s, 4, 12)
        | bitnum_intl(s, 17, 13)
        | bitnum_intl(s, 30, 14)
        | bitnum_intl(s, 9, 15)
        | bitnum_intl(s, 1, 16)
        | bitnum_intl(s, 7, 17)
        | bitnum_intl(s, 23, 18)
        | bitnum_intl(s, 13, 19)
        | bitnum_intl(s, 31, 20)
        | bitnum_intl(s, 26, 21)
        | bitnum_intl(s, 2, 22)
        | bitnum_intl(s, 8, 23)
        | bitnum_intl(s, 18, 24)
        | bitnum_intl(s, 12, 25)
        | bitnum_intl(s, 29, 26)
        | bitnum_intl(s, 5, 27)
        | bitnum_intl(s, 21, 28)
        | bitnum_intl(s, 10, 29)
        | bitnum_intl(s, 3, 30)
        | bitnum_intl(s, 24, 31)
}

pub fn des_key_setup(key: &[u8; 8], mode: DesMode) -> DesSchedule {
    const KEY_RND_SHIFT: [u32; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
    const KEY_PERM_C: [usize; 28] = [
        56, 48, 40, 32, 24, 16, 8, 0, 57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2,
        59, 51, 43, 35,
    ];
    const KEY_PERM_D: [usize; 28] = [
        62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37, 29, 21, 13, 5, 60, 52, 44, 36, 28, 20, 12,
        4, 27, 19, 11, 3,
    ];
    const KEY_COMPRESSION: [u32; 48] = [
        13, 16, 10, 23, 0, 4, 2, 27, 14, 5, 20, 9, 22, 18, 11, 3, 25, 7, 15, 6, 26, 19, 12, 1, 40,
        51, 30, 36, 46, 54, 29, 39, 50, 44, 32, 47, 43, 48, 38, 55, 33, 52, 45, 41, 49, 35, 28, 31,
    ];

    let mut c: u32 = 0;
    let mut d: u32 = 0;
    for (i, &perm) in KEY_PERM_C.iter().enumerate() {
        c |= bitnum(key, perm, 31 - i as u32);
    }
    for (i, &perm) in KEY_PERM_D.iter().enumerate() {
        d |= bitnum(key, perm, 31 - i as u32);
    }

    let mut schedule: DesSchedule = [[0u8; 6]; 16];
    for (i, &shift) in KEY_RND_SHIFT.iter().enumerate() {
        c = ((c << shift) | (c >> (28 - shift))) & 0xffff_fff0;
        d = ((d << shift) | (d >> (28 - shift))) & 0xffff_fff0;

        let to_gen = match mode {
            DesMode::Decrypt => 15 - i,
            DesMode::Encrypt => i,
        };

        for (j, &kc) in KEY_COMPRESSION.iter().enumerate().take(24) {
            schedule[to_gen][j / 8] |= bitnum_intr(c, kc, 7 - (j % 8) as u32) as u8;
        }
        // 注意：此处严格复现 QQ 音乐历史实现中的 `kc - 27`（而非标准 DES 的 `- 28`）
        for (j, &kc) in KEY_COMPRESSION.iter().enumerate().skip(24) {
            schedule[to_gen][j / 8] |= bitnum_intr(d, kc - 27, 7 - (j % 8) as u32) as u8;
        }
    }

    schedule
}

pub fn des_crypt_block(input: &[u8; 8], schedule: &DesSchedule) -> [u8; 8] {
    let mut state = ip(input);

    for round_key in schedule.iter().take(15) {
        let t = state[1];
        state[1] = feistel_f(state[1], round_key) ^ state[0];
        state[0] = t;
    }
    state[0] ^= feistel_f(state[1], &schedule[15]);

    inv_ip(state)
}

fn three_des_schedule(key: &[u8; 24], mode: DesMode, reverse_keys: bool) -> TripleDesSchedule {
    let k0: &[u8; 8] = key[0..8].try_into().expect("8-byte key slice");
    let k1: &[u8; 8] = key[8..16].try_into().expect("8-byte key slice");
    let k2: &[u8; 8] = key[16..24].try_into().expect("8-byte key slice");

    match (mode, reverse_keys) {
        (DesMode::Encrypt, false) => [
            des_key_setup(k0, DesMode::Encrypt),
            des_key_setup(k1, DesMode::Decrypt),
            des_key_setup(k2, DesMode::Encrypt),
        ],
        (DesMode::Decrypt, true) => [
            des_key_setup(k2, DesMode::Decrypt),
            des_key_setup(k1, DesMode::Encrypt),
            des_key_setup(k0, DesMode::Decrypt),
        ],
        (DesMode::Decrypt, false) => [
            des_key_setup(k0, DesMode::Decrypt),
            des_key_setup(k1, DesMode::Encrypt),
            des_key_setup(k2, DesMode::Decrypt),
        ],
        (DesMode::Encrypt, true) => [
            des_key_setup(k2, DesMode::Encrypt),
            des_key_setup(k1, DesMode::Decrypt),
            des_key_setup(k0, DesMode::Encrypt),
        ],
    }
}

fn three_des_crypt_block(block: &[u8; 8], schedule: &TripleDesSchedule) -> [u8; 8] {
    let b1 = des_crypt_block(block, &schedule[0]);
    let b2 = des_crypt_block(&b1, &schedule[1]);
    des_crypt_block(&b2, &schedule[2])
}

fn decrypt_3des_ecb_and_inflate(encrypted: &[u8]) -> Result<String, String> {
    if encrypted.len() < 8 {
        return Err("加密歌词字节长度不足 8 字节".to_string());
    }
    let aligned_len = (encrypted.len() / 8) * 8;
    let first_block: &[u8; 8] = encrypted[0..8]
        .try_into()
        .map_err(|_| "首块长度异常".to_string())?;

    // 优先采用标准 EDE 解密顺序 D(K3)->E(K2)->D(K1)，若首块非 zlib 头则自动校验 D(K1)->E(K2)->D(K3)
    let sched_rev = three_des_schedule(QRC_DES_KEY, DesMode::Decrypt, true);
    let sched_fwd = three_des_schedule(QRC_DES_KEY, DesMode::Decrypt, false);

    let first_rev = three_des_crypt_block(first_block, &sched_rev);
    let first_fwd = three_des_crypt_block(first_block, &sched_fwd);

    let candidates = if looks_like_zlib(&first_rev) {
        vec![&sched_rev, &sched_fwd]
    } else if looks_like_zlib(&first_fwd) {
        vec![&sched_fwd, &sched_rev]
    } else {
        vec![&sched_rev, &sched_fwd]
    };

    let mut last_err = String::new();
    for sched in candidates {
        let mut decrypted = Vec::with_capacity(aligned_len);
        for chunk in encrypted[..aligned_len].as_chunks::<8>().0 {
            let out = three_des_crypt_block(chunk, sched);
            decrypted.extend_from_slice(&out);
        }

        match inflate_zlib_utf8(&decrypted) {
            Ok(text) => return Ok(text),
            Err(err) => last_err = err,
        }
    }

    Err(format!("QRC 歌词解密或解压失败: {last_err}"))
}

fn looks_like_zlib(bytes: &[u8]) -> bool {
    if bytes.len() < 2 {
        return false;
    }
    let cmf = bytes[0];
    let flg = bytes[1];
    (cmf & 0x0f) == 8 && (cmf >> 4) <= 7 && ((u16::from(cmf) * 256 + u16::from(flg)) % 31 == 0)
}

fn inflate_zlib_utf8(compressed: &[u8]) -> Result<String, String> {
    let mut decoder = ZlibDecoder::new(compressed);
    let mut out = Vec::new();
    decoder
        .read_to_end(&mut out)
        .map_err(|e| format!("zlib 解压失败: {e}"))?;

    let text = String::from_utf8(out)
        .or_else(|e| Ok::<String, String>(String::from_utf8_lossy(e.as_bytes()).into_owned()))?;
    Ok(strip_bom(&text).to_string())
}

fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

fn decode_hex(raw: &str) -> Option<Vec<u8>> {
    let trimmed = raw.trim();
    if trimmed.len() < 16 || !trimmed.len().is_multiple_of(2) {
        return None;
    }
    if !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = Vec::with_capacity(trimmed.len() / 2);
    for pair in trimmed.as_bytes().as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn looks_like_plaintext_lyric(text: &str) -> bool {
    text.contains("<QrcInfos")
        || text.contains("<Lyric_1")
        || text.contains("LyricContent=")
        || (text.contains('[') && text.contains(']') && (text.contains(':') || text.contains(',')))
}

/// 统一解密/解包来自 QQ 音乐接口的 `lyric` / `trans` / `roma` 字段：
/// 1. 已是明文 XML/LRC -> 直接返回；
/// 2. 十六进制密文 -> hex 解码 -> 自定义 3DES-EDE ECB 解密 -> zlib 解压；
/// 3. Base64 字符串 -> 解码后若为明文 UTF-8 直接返回，否则尝试自定义 3DES + zlib。
pub fn decrypt_lyric_payload(raw: &str) -> Result<String, String> {
    let trimmed = strip_bom(raw.trim());
    if trimmed.is_empty() {
        return Ok(String::new());
    }

    if looks_like_plaintext_lyric(trimmed) {
        return Ok(trimmed.to_string());
    }

    if let Some(hex_bytes) = decode_hex(trimmed) {
        return decrypt_3des_ecb_and_inflate(&hex_bytes);
    }

    if let Ok(b64_bytes) = BASE64_STANDARD.decode(trimmed) {
        if let Ok(as_utf8) = std::str::from_utf8(&b64_bytes) {
            let clean = strip_bom(as_utf8);
            if looks_like_plaintext_lyric(clean)
                || clean
                    .chars()
                    .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
            {
                return Ok(clean.to_string());
            }
        }
        if b64_bytes.len() >= 8 {
            if let Ok(text) = decrypt_3des_ecb_and_inflate(&b64_bytes) {
                return Ok(text);
            }
        }
    }

    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    fn encrypt_qrc_to_hex(plaintext: &str) -> String {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(plaintext.as_bytes()).unwrap();
        let mut compressed = encoder.finish().unwrap();
        let rem = compressed.len() % 8;
        if rem != 0 {
            compressed.resize(compressed.len() + (8 - rem), 0);
        }

        let sched = three_des_schedule(QRC_DES_KEY, DesMode::Encrypt, false);
        let mut out = String::with_capacity(compressed.len() * 2);
        for chunk in compressed.as_chunks::<8>().0 {
            let enc = three_des_crypt_block(chunk, &sched);
            for b in enc {
                out.push_str(&format!("{b:02X}"));
            }
        }
        out
    }

    #[test]
    fn custom_3des_block_roundtrip_is_exact() {
        let block = *b"QQ_QRC42";
        let enc_sched = three_des_schedule(QRC_DES_KEY, DesMode::Encrypt, false);
        let dec_sched = three_des_schedule(QRC_DES_KEY, DesMode::Decrypt, true);

        let cipher = three_des_crypt_block(&block, &enc_sched);
        assert_ne!(cipher, block);
        let plain = three_des_crypt_block(&cipher, &dec_sched);
        assert_eq!(plain, block);
    }

    #[test]
    fn qrc_hex_3des_zlib_roundtrip_with_utf8_xml() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?><QrcInfos><LyricInfo LyricCount="1"><Lyric_1 LyricType="1" LyricContent="[0,2400]晴(0,800)天(800,800)微(1600,400)风(2000,400)"/></LyricInfo></QrcInfos>"#;
        let encrypted_hex = encrypt_qrc_to_hex(xml);
        let decrypted = decrypt_lyric_payload(&encrypted_hex).expect("decrypt qrc hex");
        assert_eq!(decrypted, xml);
    }

    #[test]
    fn plaintext_and_base64_lrc_fallbacks_work() {
        let lrc = "[00:12.34]故事的小黄花\n[00:16.50]从出生那年就飘着";
        assert_eq!(decrypt_lyric_payload(lrc).unwrap(), lrc);

        let b64 = BASE64_STANDARD.encode(lrc.as_bytes());
        assert_eq!(decrypt_lyric_payload(&b64).unwrap(), lrc);
    }
}
