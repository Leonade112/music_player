//! 基于 `rustfft` 的实时频谱分析模块。
//!
//! 特性：
//! - `2048` 点滑动时域窗口 + 预计算 Hann 窗函数，降低频谱泄漏
//! - 按对数频率刻度（~40Hz 至 ~16kHz）划分为 30 根视觉均衡的频谱柱
//! - 对数 dB 归一化 + 快升慢降（Attack / Decay）阻尼平滑
//! - 复用全部缓冲区，每帧零堆内存分配

use std::f32::consts::PI;
use std::sync::Arc;

use rustfft::{num_complex::Complex, Fft, FftPlanner};

pub const FFT_SIZE: usize = 2048;
pub const SPECTRUM_BANDS: usize = 30;

const MIN_FREQ_HZ: f32 = 40.0;
const MAX_FREQ_HZ: f32 = 16_000.0;
const MIN_DB: f32 = -62.0;
const MAX_DB: f32 = -6.0;
const ATTACK_FACTOR: f32 = 0.56;
const DECAY_FACTOR: f32 = 0.84;
const IDLE_DECAY_FACTOR: f32 = 0.78;

pub struct SpectrumAnalyzer {
    fft: Arc<dyn Fft<f32>>,
    hann_window: Vec<f32>,
    time_ring: Vec<f32>,
    write_pos: usize,
    fft_buf: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    smoothed: Vec<f32>,
    band_ranges: Vec<(usize, usize)>,
    configured_rate: u32,
}

impl SpectrumAnalyzer {
    pub fn new(sample_rate: u32) -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FFT_SIZE);
        let scratch_len = fft.get_inplace_scratch_len();

        let hann_window: Vec<f32> = (0..FFT_SIZE)
            .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / (FFT_SIZE - 1) as f32).cos()))
            .collect();

        let rate = sample_rate.max(8_000);
        let band_ranges = build_log_band_ranges(rate);

        Self {
            fft,
            hann_window,
            time_ring: vec![0.0; FFT_SIZE],
            write_pos: 0,
            fft_buf: vec![Complex::new(0.0, 0.0); FFT_SIZE],
            scratch: vec![Complex::new(0.0, 0.0); scratch_len],
            smoothed: vec![0.0; SPECTRUM_BANDS],
            band_ranges,
            configured_rate: rate,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let rate = sample_rate.max(8_000);
        if rate != self.configured_rate {
            self.configured_rate = rate;
            self.band_ranges = build_log_band_ranges(rate);
        }
    }

    /// 写入最新单声道混音 PCM 样本到滑动窗口
    pub fn push_samples(&mut self, samples: &[f32]) {
        for &s in samples {
            self.time_ring[self.write_pos] = s;
            self.write_pos = (self.write_pos + 1) % FFT_SIZE;
        }
    }

    /// 计算一帧归一化后的频谱柱（0.0..=1.0）
    pub fn compute_frame(&mut self) -> Vec<f32> {
        for i in 0..FFT_SIZE {
            let idx = (self.write_pos + i) % FFT_SIZE;
            self.fft_buf[i] = Complex::new(self.time_ring[idx] * self.hann_window[i], 0.0);
        }

        self.fft
            .process_with_scratch(&mut self.fft_buf, &mut self.scratch);

        // Hann 窗的相干增益补偿约 0.5
        let norm_scale = 2.0 / (FFT_SIZE as f32 * 0.5);

        for (band_idx, &(start_bin, end_bin)) in self.band_ranges.iter().enumerate() {
            let mut sum_sq = 0.0f32;
            let mut peak = 0.0f32;
            let count = (end_bin - start_bin + 1).max(1) as f32;

            for c in &self.fft_buf[start_bin..=end_bin] {
                let mag = c.norm() * norm_scale;
                sum_sq += mag * mag;
                if mag > peak {
                    peak = mag;
                }
            }

            // 结合 RMS 与峰值，兼顾鼓点瞬态与频段丰满度
            let rms = (sum_sq / count).sqrt();
            let energy = rms * 0.55 + peak * 0.45;

            // 轻微高频感知补偿，让中高音段在视觉上更平衡
            let tilt = 1.0 + (band_idx as f32 / SPECTRUM_BANDS as f32) * 0.85;
            let db = 20.0 * (energy * tilt).max(1e-7).log10();
            let target = ((db - MIN_DB) / (MAX_DB - MIN_DB)).clamp(0.0, 1.0);

            let prev = self.smoothed[band_idx];
            let next = if target > prev {
                prev + (target - prev) * ATTACK_FACTOR
            } else {
                prev * DECAY_FACTOR + target * (1.0 - DECAY_FACTOR)
            };
            self.smoothed[band_idx] = if next < 0.008 { 0.0 } else { next };
        }

        self.smoothed.clone()
    }

    /// 暂停或空闲时平滑衰减频谱柱直至归零；返回 true 表示尚未完全归零
    pub fn decay_idle(&mut self) -> (Vec<f32>, bool) {
        let mut still_active = false;
        for val in &mut self.smoothed {
            *val *= IDLE_DECAY_FACTOR;
            if *val < 0.01 {
                *val = 0.0;
            } else {
                still_active = true;
            }
        }
        if !still_active {
            self.time_ring.fill(0.0);
        }
        (self.smoothed.clone(), still_active)
    }

    pub fn clear(&mut self) {
        self.time_ring.fill(0.0);
        self.smoothed.fill(0.0);
    }
}

fn build_log_band_ranges(sample_rate: u32) -> Vec<(usize, usize)> {
    let nyquist = sample_rate as f32 * 0.5;
    let max_hz = MAX_FREQ_HZ.min(nyquist * 0.95).max(MIN_FREQ_HZ * 2.0);
    let max_bin = (FFT_SIZE / 2) - 1;
    let hz_per_bin = sample_rate as f32 / FFT_SIZE as f32;

    let ratio = (max_hz / MIN_FREQ_HZ).powf(1.0 / SPECTRUM_BANDS as f32);
    let mut ranges = Vec::with_capacity(SPECTRUM_BANDS);
    let mut prev_end = 0usize;

    for i in 0..SPECTRUM_BANDS {
        let f_low = MIN_FREQ_HZ * ratio.powi(i as i32);
        let f_high = MIN_FREQ_HZ * ratio.powi((i + 1) as i32);

        let mut start = (f_low / hz_per_bin).floor() as usize;
        let mut end = (f_high / hz_per_bin).ceil() as usize;

        start = start.max(1).max(prev_end.saturating_add(1).min(max_bin));
        end = end.max(start).min(max_bin);
        prev_end = end;

        ranges.push((start, end));
    }

    ranges
}
