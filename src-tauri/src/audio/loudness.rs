//! 纯 Rust EBU R128 / ITU-R BS.1770-4 响度测量与柔和防削波限幅模块（零外部 C/C++ 依赖）。
//!
//! 实现细节：
//! - 两级 Biquad K 加权滤波器（Pre-filter 高架 + RLB 高通），通过双线性变换按任意采样率（44.1k/48k/96k/192kHz 等）
//!   精确计算滤波器系数，内部使用 `f64` Transposed Direct Form II 保证高频精度与零发散；
//! - 按 400ms 滑动窗（100ms 步进）累积立体声均方能量，应用 EBU R128 绝对静音门控（`-70 LUFS`）与
//!   相对门控（`-10 LU`），同时追踪全曲原始最大样本峰值 `sample_peak`；
//! - 区分模式 A（已知响度 `[-12, +10] dB` + 峰值上限保护）与模式 B（首次播放保守 `[-10, +6] dB` +
//!   `-50 LUFS` 静音前奏忽略 + >= 1.2s 有效声音后极缓平滑收敛）；
//! - 实时音频回调使用透明软削波限幅器（仅在开启响度均衡且 `|x| > 0.891` 即 `-1 dBFS` 时启用平滑 `tanh` 曲线压限至 `0.98` 以内）。

use std::f64::consts::PI;

use serde::{Deserialize, Serialize};

pub const DEFAULT_TARGET_LUFS: f32 = -14.0;
/// QQ 音乐官方 `volume.gain` 响度元数据参考基准（-18.0 LUFS，与 ReplayGain 2.0 一致）
pub const OFFICIAL_VOLUME_REF_LUFS: f32 = -18.0;
/// 开启软削波保护时允许超出 0.95/peak 的最大瞬态余量（dB），避免安静曲目因单下鼓点尖峰被锁死在 0 dB
pub const SOFT_LIMITER_MAX_HEADROOM_DB: f32 = 6.0;
/// 仅在单样本幅度超过 `-1 dBFS`（`10^(-1/20) ≈ 0.89125`）时介入软削波保护
pub const SOFT_LIMITER_THRESHOLD: f32 = 0.891;
/// 软削波渐近上限（严格小于 `±1.0`，防止整数/浮点 DAC 削波破音）
pub const SOFT_LIMITER_CEILING: f32 = 0.98;

const ABSOLUTE_GATE_LUFS: f64 = -70.0;
const LIVE_ACTIVE_GATE_LUFS: f64 = -50.0;
/// 400ms 块能量上限缓存（36,000 步 * 100ms = 1 小时），避免极端超长文件无限增长内存
const MAX_STORED_BLOCKS: usize = 36_000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LoudnessNormConfig {
    pub enabled: bool,
    pub target_lufs: f32,
}

impl Default for LoudnessNormConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            target_lufs: DEFAULT_TARGET_LUFS,
        }
    }
}

impl LoudnessNormConfig {
    pub fn sanitized(self) -> Self {
        let target = if self.target_lufs.is_finite() {
            self.target_lufs.clamp(-23.0, -8.0)
        } else {
            DEFAULT_TARGET_LUFS
        };
        Self {
            enabled: self.enabled,
            target_lufs: target,
        }
    }
}

/// 将 dB 换算为线性增益（`10^(db / 20)`）
#[inline]
pub fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// 将线性增益换算为 dB（`20 * log10(linear)`）
#[inline]
pub fn linear_to_db(linear: f32) -> f32 {
    20.0 * linear.max(1e-6).log10()
}

/// 将 QQ 音乐官方 `volume.gain`（dB，参考基准 -18.0 LUFS）换算为标准积分响度（LUFS）
#[inline]
pub fn official_gain_to_lufs(volume_gain_db: f32) -> f32 {
    OFFICIAL_VOLUME_REF_LUFS - volume_gain_db
}

/// 响度补偿增益计算（兼顾自然饱满度与防削波保护）：
/// - `is_live_mode == false`（官方 `volume` / SQLite 缓存 / ReplayGain 标签）：限幅 `[-12.0, +10.0] dB`；
/// - `is_live_mode == true`（首次实时估算）：保守限幅 `[-10.0, +6.0] dB`；
/// - 峰值上限基于实时回调的 `-1 dBFS` Soft-Knee 限幅器适度放宽 `+6.0 dB` 瞬态余量，
///   让整体偏轻但含偶发鼓点尖峰的老歌/民谣也能被真实抬升，同时极少数瞬时尖峰由 `tanh` 柔和兜住绝不削波。
pub fn compute_norm_linear_gain(
    integrated_lufs: f32,
    sample_peak: f32,
    target_lufs: f32,
    is_live_mode: bool,
) -> f32 {
    if !integrated_lufs.is_finite() || integrated_lufs <= -69.5 {
        return 1.0;
    }
    let (min_db, max_db) = if is_live_mode {
        (-10.0_f32, 6.0_f32)
    } else {
        (-12.0_f32, 10.0_f32)
    };
    let raw_gain_db = (target_lufs - integrated_lufs).clamp(min_db, max_db);
    let desired_linear = db_to_linear(raw_gain_db);
    let relaxed_peak_cap =
        (0.95 / sample_peak.max(0.01)) * db_to_linear(SOFT_LIMITER_MAX_HEADROOM_DB);
    desired_linear.min(relaxed_peak_cap).clamp(0.1, 4.0)
}

/// 透明软削波限幅器（零锁、零堆分配，专为实时音频回调设计）：
/// - `|x| <= 0.891`（`-1 dBFS`）时完全透明直通；
/// - `|x| > 0.891` 时通过 C1 连续平滑 `tanh` 曲线压缩至 `0.98` 以内，绝不输出超出 `±1.0` 的削波样本。
#[inline]
pub fn soft_limit_sample(x: f32) -> f32 {
    let abs_x = x.abs();
    if abs_x <= SOFT_LIMITER_THRESHOLD {
        return x;
    }
    let headroom = SOFT_LIMITER_CEILING - SOFT_LIMITER_THRESHOLD;
    let excess = abs_x - SOFT_LIMITER_THRESHOLD;
    let compressed = SOFT_LIMITER_THRESHOLD + headroom * (excess / headroom).tanh();
    x.signum() * compressed.min(SOFT_LIMITER_CEILING)
}

/// 二阶 IIR Biquad 滤波器（双声道独立 Transposed Direct Form II 状态，f64 内部运算防精度漂移）
#[derive(Debug, Clone)]
struct StereoBiquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1_l: f64,
    z2_l: f64,
    z1_r: f64,
    z2_r: f64,
}

impl StereoBiquad {
    /// ITU-R BS.1770-4 Stage 1：头模声学预加重高架滤波器（按任意采样率动态双线性变换）
    fn k_weighting_stage1(sample_rate: u32) -> Self {
        let fs = f64::from(sample_rate.max(8_000));
        let f0 = 1681.974450955533_f64;
        let db = 3.999843853973347_f64;
        let q = 0.7071752369554196_f64;

        let k = (PI * f0 / fs).tan();
        let vh = 10.0_f64.powf(db / 20.0);
        let vb = vh.powf(0.4996667741545416);
        let k2 = k * k;
        let a0 = 1.0 + k / q + k2;

        Self {
            b0: (vh + vb * k / q + k2) / a0,
            b1: 2.0 * (k2 - vh) / a0,
            b2: (vh - vb * k / q + k2) / a0,
            a1: 2.0 * (k2 - 1.0) / a0,
            a2: (1.0 - k / q + k2) / a0,
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
        }
    }

    /// ITU-R BS.1770-4 Stage 2：RLB 低频滚降高通滤波器（按任意采样率动态双线性变换）
    fn k_weighting_stage2(sample_rate: u32) -> Self {
        let fs = f64::from(sample_rate.max(8_000));
        let f0 = 38.13547087602444_f64;
        let q = 0.5003270373238773_f64;

        let k = (PI * f0 / fs).tan();
        let k2 = k * k;
        let a0 = 1.0 + k / q + k2;

        Self {
            b0: 1.0 / a0,
            b1: -2.0 / a0,
            b2: 1.0 / a0,
            a1: 2.0 * (k2 - 1.0) / a0,
            a2: (1.0 - k / q + k2) / a0,
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
        }
    }

    #[inline]
    fn process_stereo(&mut self, l: f64, r: f64) -> (f64, f64) {
        let out_l = self.b0 * l + self.z1_l;
        self.z1_l = self.b1 * l - self.a1 * out_l + self.z2_l;
        self.z2_l = self.b2 * l - self.a2 * out_l;

        let out_r = self.b0 * r + self.z1_r;
        self.z1_r = self.b1 * r - self.a1 * out_r + self.z2_r;
        self.z2_r = self.b2 * r - self.a2 * out_r;

        (out_l, out_r)
    }

    fn reset_filter_state(&mut self) {
        self.z1_l = 0.0;
        self.z2_l = 0.0;
        self.z1_r = 0.0;
        self.z2_r = 0.0;
    }
}

/// 纯 Rust EBU R128 积分响度与峰值分析器（立体声交错 f32 输入）
pub struct LoudnessAnalyzer {
    stage1: StereoBiquad,
    stage2: StereoBiquad,
    sub_block_frames: usize,
    sub_accum_l: f64,
    sub_accum_r: f64,
    sub_accum_count: usize,
    /// 最近 4 个 100ms 子块的能量环形缓冲（合并构成 400ms 滑动门控块）
    ring_l: [f64; 4],
    ring_r: [f64; 4],
    ring_pos: usize,
    ring_filled: usize,
    /// 通过 `-70 LUFS` 绝对静音门控的全部 400ms 块能量（用于标准 EBU R128 积分响度）
    abs_gated_blocks: Vec<f64>,
    /// 通过 `-50 LUFS` 活跃门控的 400ms 块能量（用于首次实时模式 B，忽略安静前奏）
    live_active_blocks: Vec<f64>,
    sample_peak: f32,
}

impl LoudnessAnalyzer {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(8_000);
        let sub_block_frames = ((sr as f64) * 0.1).round().max(1.0) as usize;
        Self {
            stage1: StereoBiquad::k_weighting_stage1(sr),
            stage2: StereoBiquad::k_weighting_stage2(sr),
            sub_block_frames,
            sub_accum_l: 0.0,
            sub_accum_r: 0.0,
            sub_accum_count: 0,
            ring_l: [0.0; 4],
            ring_r: [0.0; 4],
            ring_pos: 0,
            ring_filled: 0,
            abs_gated_blocks: Vec::with_capacity(512),
            live_active_blocks: Vec::with_capacity(512),
            sample_peak: 0.0,
        }
    }

    /// Seek 跳转后重置滤波器与局部 100ms 累加状态（保留已累积的历史块统计以持续提升准确度）
    pub fn reset_transient_state(&mut self) {
        self.stage1.reset_filter_state();
        self.stage2.reset_filter_state();
        self.sub_accum_l = 0.0;
        self.sub_accum_r = 0.0;
        self.sub_accum_count = 0;
        self.ring_l = [0.0; 4];
        self.ring_r = [0.0; 4];
        self.ring_pos = 0;
        self.ring_filled = 0;
    }

    /// 推入立体声交错 `f32` PCM 块；返回本次新增完成的 100ms 滑动块数量
    pub fn push_interleaved(&mut self, stereo_pcm: &[f32]) -> usize {
        let mut completed_steps = 0usize;
        let abs_thresh = lufs_to_energy(ABSOLUTE_GATE_LUFS);
        let live_thresh = lufs_to_energy(LIVE_ACTIVE_GATE_LUFS);

        for &[l, r] in stereo_pcm.as_chunks::<2>().0 {
            let peak_here = l.abs().max(r.abs());
            if peak_here > self.sample_peak {
                self.sample_peak = peak_here;
            }

            let (s1_l, s1_r) = self.stage1.process_stereo(f64::from(l), f64::from(r));
            let (kw_l, kw_r) = self.stage2.process_stereo(s1_l, s1_r);

            self.sub_accum_l += kw_l * kw_l;
            self.sub_accum_r += kw_r * kw_r;
            self.sub_accum_count += 1;

            if self.sub_accum_count >= self.sub_block_frames {
                let inv = 1.0 / (self.sub_accum_count as f64);
                self.ring_l[self.ring_pos] = self.sub_accum_l * inv;
                self.ring_r[self.ring_pos] = self.sub_accum_r * inv;
                self.ring_pos = (self.ring_pos + 1) % 4;
                if self.ring_filled < 4 {
                    self.ring_filled += 1;
                }
                self.sub_accum_l = 0.0;
                self.sub_accum_r = 0.0;
                self.sub_accum_count = 0;

                if self.ring_filled == 4 {
                    let mean_l = (self.ring_l[0] + self.ring_l[1] + self.ring_l[2] + self.ring_l[3]) * 0.25;
                    let mean_r = (self.ring_r[0] + self.ring_r[1] + self.ring_r[2] + self.ring_r[3]) * 0.25;
                    // ITU-R BS.1770-4 立体声通道权重 G_L = 1.0, G_R = 1.0
                    let block_energy = mean_l + mean_r;

                    if block_energy >= abs_thresh && self.abs_gated_blocks.len() < MAX_STORED_BLOCKS {
                        self.abs_gated_blocks.push(block_energy);
                    }
                    if block_energy >= live_thresh
                        && self.live_active_blocks.len() < MAX_STORED_BLOCKS
                    {
                        self.live_active_blocks.push(block_energy);
                    }
                    completed_steps += 1;
                }
            }
        }

        completed_steps
    }

    pub fn sample_peak(&self) -> f32 {
        self.sample_peak
    }

    /// 累计已分析的有效非静音音频时长（秒，基于 `>= -50 LUFS` 的 100ms 步进块）
    pub fn active_seconds(&self) -> f32 {
        self.live_active_blocks.len() as f32 * 0.1
    }

    /// 标准 EBU R128 积分响度（`-70 LUFS` 绝对门控 + `-10 LU` 相对门控）；静音返回 `None`
    pub fn integrated_lufs(&self) -> Option<f32> {
        compute_relative_gated_lufs(&self.abs_gated_blocks)
    }

    /// 首次播放实时估算响度（忽略低于 `-50 LUFS` 的安静/前奏，且有效声音累计 >= 1.2 秒后才输出）
    pub fn live_active_lufs(&self) -> Option<f32> {
        if self.live_active_blocks.len() < 12 {
            return None;
        }
        compute_relative_gated_lufs(&self.live_active_blocks)
    }
}

#[inline]
fn lufs_to_energy(lufs: f64) -> f64 {
    10.0_f64.powf((lufs + 0.691) / 10.0)
}

fn compute_relative_gated_lufs(blocks: &[f64]) -> Option<f32> {
    if blocks.is_empty() {
        return None;
    }
    let avg_abs = blocks.iter().sum::<f64>() / (blocks.len() as f64);
    if !avg_abs.is_finite() || avg_abs <= 0.0 {
        return None;
    }

    // 相对门控：-10 LU 对应线性功率阈值 0.1 * avg_abs
    let rel_thresh = avg_abs * 0.1;
    let mut rel_sum = 0.0_f64;
    let mut rel_count = 0usize;
    for &e in blocks {
        if e >= rel_thresh {
            rel_sum += e;
            rel_count += 1;
        }
    }
    if rel_count == 0 {
        return None;
    }
    let avg_rel = rel_sum / (rel_count as f64);
    if !avg_rel.is_finite() || avg_rel <= 0.0 {
        return None;
    }

    Some((-0.691 + 10.0 * avg_rel.log10()) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generate_stereo_sine(sample_rate: u32, freq_hz: f32, amp: f32, secs: f32) -> Vec<f32> {
        let frames = ((sample_rate as f32) * secs) as usize;
        let mut pcm = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 / sample_rate as f32;
            let s = (2.0 * std::f32::consts::PI * freq_hz * t).sin() * amp;
            pcm.push(s);
            pcm.push(s);
        }
        pcm
    }

    #[test]
    fn silence_never_triggers_invalid_gain() {
        let mut analyzer = LoudnessAnalyzer::new(48_000);
        let silence = vec![0.0f32; 48_000 * 4 * 2];
        analyzer.push_interleaved(&silence);

        assert_eq!(analyzer.integrated_lufs(), None);
        assert_eq!(analyzer.live_active_lufs(), None);
        assert_eq!(analyzer.sample_peak(), 0.0);

        // 即使传入极低/NaN/无限响度，增益计算也必须回退到安全 1.0
        assert_eq!(compute_norm_linear_gain(-80.0, 0.0, -14.0, false), 1.0);
        assert_eq!(compute_norm_linear_gain(f32::NAN, 0.0, -14.0, false), 1.0);
    }

    #[test]
    fn measures_6db_difference_between_minus14_and_minus20_lufs_across_sample_rates() {
        for sr in [44_100u32, 48_000, 96_000] {
            // 1kHz 立体声正弦波，幅度相差 6.0 dB（2x 振幅）
            let amp_louder = db_to_linear(-14.0);
            let amp_quieter = db_to_linear(-20.0);

            let sig_louder = generate_stereo_sine(sr, 1_000.0, amp_louder, 3.0);
            let sig_quieter = generate_stereo_sine(sr, 1_000.0, amp_quieter, 3.0);

            let mut a1 = LoudnessAnalyzer::new(sr);
            a1.push_interleaved(&sig_louder);
            let lufs_louder = a1.integrated_lufs().expect("louder LUFS");

            let mut a2 = LoudnessAnalyzer::new(sr);
            a2.push_interleaved(&sig_quieter);
            let lufs_quieter = a2.integrated_lufs().expect("quieter LUFS");

            let diff = lufs_louder - lufs_quieter;
            assert!(
                (diff - 6.0).abs() <= 0.5,
                "sample_rate={sr}: expected 6.0 dB ± 0.5 dB difference, got louder={lufs_louder:.2}, quieter={lufs_quieter:.2}, diff={diff:.2}"
            );
            assert!(
                (a1.sample_peak() - amp_louder).abs() < 0.01,
                "sample peak should track signal amplitude"
            );
        }
    }

    #[test]
    fn soft_limiter_is_transparent_below_threshold_and_never_exceeds_unity() {
        // 低于 -1 dBFS (0.891) 完全透明直通
        for &x in &[0.0_f32, 0.25, -0.5, 0.89, -0.891] {
            assert_eq!(soft_limit_sample(x), x);
        }

        // 极端大输入（高达 ±10.0）也绝不输出超出 ±1.0 的削波样本，且单调保持符号
        let mut prev = 0.0_f32;
        for step in 1..=100 {
            let x = step as f32 * 0.1;
            let limited = soft_limit_sample(x);
            assert!(limited > 0.0 && limited < 1.0, "limited({x})={limited} must be in (0, 1)");
            assert!(limited >= prev, "soft limiter must be monotonically non-decreasing");
            assert_eq!(soft_limit_sample(-x), -limited, "soft limiter must be odd-symmetric");
            prev = limited;
        }
    }

    #[test]
    fn official_volume_gain_converts_to_lufs_and_lifts_quiet_high_peak_tracks() {
        // 响度偏大的现代流行曲：official volume.gain = -6.0 dB -> integrated = -12.0 LUFS -> 目标 -14 LUFS 需衰减 -2.0 dB
        let loud_lufs = official_gain_to_lufs(-6.0);
        assert!((loud_lufs - (-12.0)).abs() < 0.001);
        let loud_gain_db = linear_to_db(compute_norm_linear_gain(loud_lufs, 0.99, -14.0, false));
        assert!((loud_gain_db - (-2.0)).abs() < 0.05);

        // 整体轻柔但带 0.98 偶发尖峰的老歌/民谣：official volume.gain = +2.0 dB -> integrated = -20.0 LUFS
        // 目标 -14 LUFS 应获得约 +5.7 dB 明显抬升（不再被 0.95/peak 锁死在 0 dB）
        let quiet_lufs = official_gain_to_lufs(2.0);
        assert!((quiet_lufs - (-20.0)).abs() < 0.001);
        let quiet_gain_db = linear_to_db(compute_norm_linear_gain(quiet_lufs, 0.98, -14.0, false));
        assert!(
            quiet_gain_db > 5.0 && quiet_gain_db <= 6.0,
            "quiet high-peak track should be lifted ~+5.7 dB with soft-limiter headroom, got {quiet_gain_db:.2} dB"
        );
    }
}
