//! 音频输出抽象层：`cpal` 共享模式 + Windows `wasapi` 独占模式（Bit-Perfect）。
//!
//! 实时线程铁律：
//! - 音频输出回调内绝不加任何 `Mutex` 锁、绝不做堆内存分配、绝不打印日志或调用 Tauri IPC；
//! - 仅做：无锁 `ringbuf` 读样 -> 原子目标音量 + 平滑防爆音斜坡 -> 原子递增已播放帧数 -> 非阻塞投递频谱缓冲；
//! - 当 Windows 设备（如蓝牙耳机）不支持 WASAPI 独占模式或原生采样率时，自动优雅回退至 `cpal` 共享模式。

use std::f32::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig, SupportedStreamConfig};
use ringbuf::traits::{Consumer, Observer, Producer};
use ringbuf::{HeapCons, HeapProd};
use serde::{Deserialize, Serialize};

use crate::audio::loudness::soft_limit_sample;

const STEREO_CHANNELS: usize = 2;

/// 播放/恢复平滑余弦渐强时长（毫秒）
pub const FADE_IN_PLAY_MS: u32 = 250;
/// 暂停平滑余弦渐弱时长（毫秒）
pub const FADE_OUT_PAUSE_MS: u32 = 280;
/// Seek 跳转后短促柔滑渐强时长（毫秒）
pub const FADE_IN_SEEK_MS: u32 = 50;
/// 切歌新曲启动前的静音预热前导帧时长（毫秒），避免声卡/DAC/蓝牙耳机吞掉第一个鼓点或首字
pub const TRACK_LEAD_IN_SILENCE_MS: u32 = 120;
/// 曲目环形缓冲播空后预留的硬件/WASAPI 缓冲排空及曲间呼吸时长（毫秒），彻底根治吞结尾
pub const EOF_HARDWARE_DRAIN_MS: u32 = 200;
/// 默认曲间渐进渐出时长（毫秒）
pub const DEFAULT_TRACK_FADE_MS: u32 = 1_000;
/// 音量滑块无拉链噪声平滑过渡时长（秒）
const VOLUME_SMOOTH_SECS: f32 = 0.025;
/// 响度均衡增益无抽吸平滑斜坡时长（秒）
const NORM_GAIN_SMOOTH_SECS: f32 = 0.150;

/// 曲间渐进渐出配置（持久化至 SQLite `app_settings`）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TrackFadeConfig {
    pub enabled: bool,
    pub duration_ms: u32,
}

impl Default for TrackFadeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            duration_ms: DEFAULT_TRACK_FADE_MS,
        }
    }
}

impl TrackFadeConfig {
    pub fn sanitized(self) -> Self {
        Self {
            enabled: self.enabled,
            duration_ms: self.duration_ms.clamp(100, 3_000),
        }
    }

    /// 曲首渐入时长（上限严格控制在 <= 550ms，避免吃掉有节奏感的开头）
    pub fn intro_fade_ms(self) -> u32 {
        if !self.enabled {
            0
        } else {
            (self.duration_ms / 3).clamp(120, 550)
        }
    }

    /// 手动切歌时的短促余弦渐弱时长（180~240ms，流畅收尾且绝不拖沓）
    pub fn switch_fade_out_ms(self) -> u32 {
        if !self.enabled {
            0
        } else {
            self.duration_ms.clamp(180, 240)
        }
    }

    /// 自然曲尾渐弱时长（柔和 300ms / 经典 1000ms / 舒缓 2000ms）
    pub fn outro_fade_ms(self) -> u32 {
        if !self.enabled {
            0
        } else {
            self.sanitized().duration_ms
        }
    }
}

pub const GATE_PAUSED: u8 = 0;
pub const GATE_PLAYING: u8 = 1;
pub const GATE_STOPPED: u8 = 2;

static MONOTONIC_EPOCH: OnceLock<Instant> = OnceLock::new();

/// 无锁单调递增毫秒时间戳（供实时音频回调更新看门狗心跳，零锁零堆分配）
#[inline]
pub fn monotonic_ms() -> u64 {
    let epoch = MONOTONIC_EPOCH.get_or_init(Instant::now);
    epoch.elapsed().as_millis() as u64
}

/// 播放设备信息（暴露给前端设置弹窗）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceInfo {
    pub name: String,
    pub is_default: bool,
}

/// 实时音频输出与控制线程之间的纯无锁原子共享状态
pub struct AudioRtShared {
    pub is_playing: AtomicBool,
    pub gate_target: AtomicU8,
    pub fade_duration_ms: AtomicU32,
    pub gate_seq: AtomicU64,
    pub is_fading_out: AtomicBool,
    pub target_volume_bits: AtomicU32,
    /// 响度均衡实时开关：为 `false` 时回调完全旁路（增益恒为 1.0 且不经限幅器，保持独占 Bit-Perfect 直通）
    pub loudness_norm_enabled: AtomicBool,
    /// 响度均衡目标线性增益（IEEE 754 `f32::to_bits`，零锁原子更新）
    pub target_norm_gain_bits: AtomicU32,
    /// 新曲起播时待消费的静音预热前导时长（毫秒），由回调在 `generation` 切换时原子取走
    pub pending_lead_in_ms: AtomicU32,
    /// 当前播放段的起始偏移（毫秒，供回调无锁精确推算自然曲尾渐弱区间）
    pub seek_offset_ms_rt: AtomicU64,
    /// 自然曲尾渐弱起始/结束毫秒（均为 0 或 `end <= start` 时禁用曲尾渐弱）
    pub outro_fade_start_ms: AtomicU64,
    pub outro_fade_end_ms: AtomicU64,
    pub generation: AtomicU64,
    pub played_frames: AtomicU64,
    /// 当前曲目真实累计播放帧数（暂停不计入，Seek 拖动不重置/不虚增，仅在切歌或停止时清零）
    pub cumulative_listened_frames: AtomicU64,
    pub decoder_eof: AtomicBool,
    pub playback_finished: AtomicBool,
    pub sample_rate: AtomicU32,
    /// 输出流存活标记：`cpal` 错误回调或 `wasapi` 失活退出时立即置 `false`
    pub output_alive: AtomicBool,
    /// 实时渲染回调最近一次运行时的单调毫秒时间戳（用于 1500ms 卡死看门狗）
    pub last_callback_heartbeat_ms: AtomicU64,
}

impl AudioRtShared {
    pub fn new(initial_volume: f32) -> Self {
        let now = monotonic_ms();
        Self {
            is_playing: AtomicBool::new(false),
            gate_target: AtomicU8::new(GATE_PAUSED),
            fade_duration_ms: AtomicU32::new(FADE_IN_PLAY_MS),
            gate_seq: AtomicU64::new(1),
            is_fading_out: AtomicBool::new(false),
            target_volume_bits: AtomicU32::new(initial_volume.clamp(0.0, 1.0).to_bits()),
            loudness_norm_enabled: AtomicBool::new(false),
            target_norm_gain_bits: AtomicU32::new(1.0_f32.to_bits()),
            pending_lead_in_ms: AtomicU32::new(0),
            seek_offset_ms_rt: AtomicU64::new(0),
            outro_fade_start_ms: AtomicU64::new(0),
            outro_fade_end_ms: AtomicU64::new(0),
            generation: AtomicU64::new(1),
            played_frames: AtomicU64::new(0),
            cumulative_listened_frames: AtomicU64::new(0),
            decoder_eof: AtomicBool::new(false),
            playback_finished: AtomicBool::new(false),
            sample_rate: AtomicU32::new(48_000),
            output_alive: AtomicBool::new(false),
            last_callback_heartbeat_ms: AtomicU64::new(now),
        }
    }

    pub fn set_volume(&self, volume: f32) {
        self.target_volume_bits
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.target_volume_bits.load(Ordering::Relaxed))
    }

    pub fn set_loudness_norm(&self, enabled: bool, linear_gain: f32) {
        let safe_gain = if enabled && linear_gain.is_finite() {
            linear_gain.clamp(0.1, 4.0)
        } else {
            1.0
        };
        self.target_norm_gain_bits
            .store(safe_gain.to_bits(), Ordering::Release);
        self.loudness_norm_enabled.store(enabled, Ordering::Release);
    }

    #[inline]
    pub fn is_loudness_norm_enabled(&self) -> bool {
        self.loudness_norm_enabled.load(Ordering::Acquire)
    }

    #[inline]
    pub fn target_norm_gain(&self) -> f32 {
        f32::from_bits(self.target_norm_gain_bits.load(Ordering::Acquire))
    }

    pub fn set_lead_in_ms(&self, ms: u32) {
        self.pending_lead_in_ms.store(ms, Ordering::Release);
    }

    pub fn set_seek_offset_ms(&self, offset_ms: u64) {
        self.seek_offset_ms_rt.store(offset_ms, Ordering::Release);
    }

    pub fn set_outro_fade_window(&self, start_ms: u64, end_ms: u64) {
        if end_ms > start_ms {
            self.outro_fade_start_ms.store(start_ms, Ordering::Release);
            self.outro_fade_end_ms.store(end_ms, Ordering::Release);
        } else {
            self.outro_fade_start_ms.store(0, Ordering::Release);
            self.outro_fade_end_ms.store(0, Ordering::Release);
        }
    }

    pub fn request_play(&self, fade_ms: u32) {
        self.fade_duration_ms.store(fade_ms, Ordering::Release);
        self.gate_target.store(GATE_PLAYING, Ordering::Release);
        self.is_playing.store(true, Ordering::Release);
        self.gate_seq.fetch_add(1, Ordering::AcqRel);
    }

    pub fn request_pause(&self, fade_ms: u32) {
        self.fade_duration_ms.store(fade_ms, Ordering::Release);
        self.gate_target.store(GATE_PAUSED, Ordering::Release);
        self.is_playing.store(false, Ordering::Release);
        self.gate_seq.fetch_add(1, Ordering::AcqRel);
    }

    pub fn request_hard_stop(&self) {
        self.fade_duration_ms.store(0, Ordering::Release);
        self.gate_target.store(GATE_STOPPED, Ordering::Release);
        self.is_playing.store(false, Ordering::Release);
        self.is_fading_out.store(false, Ordering::Release);
        self.gate_seq.fetch_add(1, Ordering::AcqRel);
    }

    pub fn mark_output_opened(&self, sample_rate: u32) {
        self.sample_rate.store(sample_rate, Ordering::Release);
        self.last_callback_heartbeat_ms
            .store(monotonic_ms(), Ordering::Release);
        self.output_alive.store(true, Ordering::Release);
    }

    pub fn heartbeat_age_ms(&self) -> u64 {
        let last = self.last_callback_heartbeat_ms.load(Ordering::Acquire);
        monotonic_ms().saturating_sub(last)
    }

    pub fn bump_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn reset_playback_counters(&self) {
        self.played_frames.store(0, Ordering::Release);
        self.decoder_eof.store(false, Ordering::Release);
        self.playback_finished.store(false, Ordering::Release);
    }

    pub fn reset_cumulative_listened(&self) {
        self.cumulative_listened_frames.store(0, Ordering::Release);
    }

    pub fn cumulative_listened_ms(&self) -> u64 {
        let frames = self.cumulative_listened_frames.load(Ordering::Acquire);
        let sr = u64::from(self.sample_rate.load(Ordering::Acquire).max(1));
        frames.saturating_mul(1_000) / sr
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvelopePhase {
    Paused,
    FadingIn,
    Playing,
    FadingOut,
}

/// 实时音频回调专属无锁 DSP 状态（仅在实时音频线程内部持有与修改）
pub(crate) struct RtRenderKernel {
    shared: Arc<AudioRtShared>,
    pcm_cons: HeapCons<f32>,
    spec_prod: HeapProd<f32>,
    sample_rate: u32,
    observed_generation: u64,
    observed_gate_seq: u64,
    phase: EnvelopePhase,
    envelope_gain: f32,
    fade_start_gain: f32,
    fade_target_gain: f32,
    fade_elapsed_frames: u32,
    fade_total_frames: u32,
    smoothed_volume: f32,
    volume_step_per_frame: f32,
    smoothed_norm_gain: f32,
    norm_step_per_frame: f32,
    lead_in_remaining_frames: u32,
    eof_drain_frames: u32,
    eof_drain_target_frames: u32,
}

impl RtRenderKernel {
    pub(crate) fn new(
        shared: Arc<AudioRtShared>,
        pcm_cons: HeapCons<f32>,
        spec_prod: HeapProd<f32>,
        sample_rate: u32,
    ) -> Self {
        let sr = sample_rate.max(8_000);
        let initial_gen = shared.generation.load(Ordering::Acquire);
        let initial_vol = shared.volume();
        let initial_norm = if shared.is_loudness_norm_enabled() {
            shared.target_norm_gain()
        } else {
            1.0
        };
        let vol_frames = ((sr as f32) * VOLUME_SMOOTH_SECS).max(64.0);
        let norm_frames = ((sr as f32) * NORM_GAIN_SMOOTH_SECS).max(64.0);
        let eof_drain_target_frames = (sr.saturating_mul(EOF_HARDWARE_DRAIN_MS)) / 1_000;
        let mut kernel = Self {
            shared,
            pcm_cons,
            spec_prod,
            sample_rate: sr,
            observed_generation: initial_gen,
            observed_gate_seq: 0,
            phase: EnvelopePhase::Paused,
            envelope_gain: 0.0,
            fade_start_gain: 0.0,
            fade_target_gain: 0.0,
            fade_elapsed_frames: 0,
            fade_total_frames: 1,
            smoothed_volume: initial_vol,
            volume_step_per_frame: 1.0 / vol_frames,
            smoothed_norm_gain: initial_norm,
            norm_step_per_frame: 1.0 / norm_frames,
            lead_in_remaining_frames: 0,
            eof_drain_frames: 0,
            eof_drain_target_frames,
        };
        kernel.sync_gate_transition();
        kernel
    }

    #[inline]
    fn start_cosine_fade(&mut self, target_gain: f32, duration_ms: u32, next_phase: EnvelopePhase) {
        let start = self.envelope_gain.clamp(0.0, 1.0);
        let distance = (target_gain - start).abs();
        if duration_ms == 0 || distance <= 0.0001 {
            self.envelope_gain = target_gain;
            self.fade_start_gain = target_gain;
            self.fade_target_gain = target_gain;
            self.fade_elapsed_frames = 0;
            self.fade_total_frames = 1;
            self.phase = if target_gain >= 0.9999 {
                EnvelopePhase::Playing
            } else {
                EnvelopePhase::Paused
            };
            self.shared
                .is_fading_out
                .store(self.phase == EnvelopePhase::FadingOut, Ordering::Release);
            return;
        }

        // 中途反向切换时按剩余行程比例缩放时长，保持手感干脆且曲线 C1 连续零爆音
        let base_frames = (self.sample_rate as f32) * (duration_ms as f32 / 1000.0);
        let scaled_frames = (base_frames * distance.clamp(0.15, 1.0)).round().max(1.0) as u32;
        self.fade_start_gain = start;
        self.fade_target_gain = target_gain;
        self.fade_elapsed_frames = 0;
        self.fade_total_frames = scaled_frames;
        self.phase = next_phase;
        self.shared
            .is_fading_out
            .store(self.phase == EnvelopePhase::FadingOut, Ordering::Release);
    }

    #[inline]
    fn sync_gate_transition(&mut self) {
        let seq = self.shared.gate_seq.load(Ordering::Acquire);
        if seq == self.observed_gate_seq {
            return;
        }
        self.observed_gate_seq = seq;

        let target = self.shared.gate_target.load(Ordering::Acquire);
        let fade_ms = self.shared.fade_duration_ms.load(Ordering::Acquire);

        match target {
            GATE_PLAYING => {
                if fade_ms == 0 {
                    self.envelope_gain = 1.0;
                    self.fade_start_gain = 1.0;
                    self.fade_target_gain = 1.0;
                    self.fade_elapsed_frames = 0;
                    self.fade_total_frames = 1;
                    self.phase = EnvelopePhase::Playing;
                    self.shared.is_fading_out.store(false, Ordering::Release);
                } else if self.envelope_gain < 0.9999 {
                    self.start_cosine_fade(1.0, fade_ms, EnvelopePhase::FadingIn);
                } else {
                    self.phase = EnvelopePhase::Playing;
                    self.shared.is_fading_out.store(false, Ordering::Release);
                }
            }
            GATE_PAUSED => {
                if self.envelope_gain > 0.0001 {
                    self.start_cosine_fade(0.0, fade_ms.max(1), EnvelopePhase::FadingOut);
                } else {
                    self.envelope_gain = 0.0;
                    self.phase = EnvelopePhase::Paused;
                    self.shared.is_fading_out.store(false, Ordering::Release);
                }
            }
            _ => {
                // GATE_STOPPED：硬停止立即归零静音
                self.envelope_gain = 0.0;
                self.phase = EnvelopePhase::Paused;
                self.shared.is_fading_out.store(false, Ordering::Release);
            }
        }
    }

    #[inline]
    fn advance_envelope_frame(&mut self) {
        match self.phase {
            EnvelopePhase::FadingIn | EnvelopePhase::FadingOut => {
                self.fade_elapsed_frames = self.fade_elapsed_frames.saturating_add(1);
                if self.fade_elapsed_frames >= self.fade_total_frames {
                    self.envelope_gain = self.fade_target_gain;
                    if self.phase == EnvelopePhase::FadingIn {
                        self.phase = EnvelopePhase::Playing;
                    } else {
                        self.phase = EnvelopePhase::Paused;
                        self.shared.is_fading_out.store(false, Ordering::Release);
                    }
                } else {
                    // 统一余弦包络：
                    // 0 -> 1 退化为 0.5 * (1 - cos(π * t))
                    // 1 -> 0 退化为 0.5 * (1 + cos(π * t))
                    // 任意瞬时值反向过渡均 C1 平滑连续、零突变爆音
                    let t = self.fade_elapsed_frames as f32 / self.fade_total_frames as f32;
                    let curve = 0.5 * (1.0 - (PI * t).cos());
                    self.envelope_gain =
                        self.fade_start_gain + (self.fade_target_gain - self.fade_start_gain) * curve;
                }
            }
            EnvelopePhase::Playing => {
                self.envelope_gain = 1.0;
            }
            EnvelopePhase::Paused => {
                self.envelope_gain = 0.0;
            }
        }
    }

    /// 渲染 `frames` 帧立体声交错 f32 样本到 `out`（`out.len() == frames * 2`）。
    /// 保证：零 Mutex、零堆分配、零阻塞、零日志。
    #[inline]
    pub(crate) fn render_stereo_f32(&mut self, out: &mut [f32]) {
        // 单条原子 Store 上报实时渲染回调心跳，供看门狗 1500ms 卡死检测
        self.shared
            .last_callback_heartbeat_ms
            .store(monotonic_ms(), Ordering::Relaxed);

        let gen = self.shared.generation.load(Ordering::Acquire);
        if gen != self.observed_generation {
            self.observed_generation = gen;
            // Seek 或切歌时立即清空环形缓冲中的残留旧帧，并将包络归零后平滑淡入新帧
            self.pcm_cons.clear();
            self.envelope_gain = 0.0;
            self.phase = EnvelopePhase::Paused;
            self.eof_drain_frames = 0;
            self.shared.is_fading_out.store(false, Ordering::Release);
            // 切歌瞬间在包络为 0 时直接对齐新曲目的初始静态响度增益（00:00 无抽吸）
            self.smoothed_norm_gain = if self.shared.is_loudness_norm_enabled() {
                self.shared.target_norm_gain()
            } else {
                1.0
            };
            // 消费新曲起播前导静音预热时长（如 ~120ms），避免声卡/蓝牙吞掉第一个鼓点或首字
            let lead_in_ms = self.shared.pending_lead_in_ms.swap(0, Ordering::AcqRel);
            self.lead_in_remaining_frames =
                (self.sample_rate.saturating_mul(lead_in_ms)) / 1_000;
            // 强制重新同步 gate（如正在播放时 Seek，自动以短促 50ms 淡入）
            self.observed_gate_seq = 0;
        }

        self.sync_gate_transition();

        let target_vol = self.shared.volume();
        let vol_step = self.volume_step_per_frame;
        let norm_enabled = self.shared.is_loudness_norm_enabled();
        let target_norm = if norm_enabled {
            self.shared.target_norm_gain()
        } else {
            1.0
        };
        let norm_step = self.norm_step_per_frame;
        let base_played_frames = self.shared.played_frames.load(Ordering::Relaxed);
        let seek_offset_ms = self.shared.seek_offset_ms_rt.load(Ordering::Acquire);
        let outro_start_ms = self.shared.outro_fade_start_ms.load(Ordering::Acquire);
        let outro_end_ms = self.shared.outro_fade_end_ms.load(Ordering::Acquire);
        let outro_active = outro_end_ms > outro_start_ms;
        let sr_u64 = u64::from(self.sample_rate.max(1));
        let mut played_now: u64 = 0;

        for frame in out.as_chunks_mut::<STEREO_CHANNELS>().0 {
            // 独立 ~25ms 快速无拉链噪声音量平滑
            let vol_diff = target_vol - self.smoothed_volume;
            if vol_diff.abs() <= vol_step {
                self.smoothed_volume = target_vol;
            } else if vol_diff > 0.0 {
                self.smoothed_volume += vol_step;
            } else {
                self.smoothed_volume -= vol_step;
            }

            // 独立 ~150ms 响度均衡增益平滑斜坡（关闭时平稳回落至恒定 1.0）
            let norm_diff = target_norm - self.smoothed_norm_gain;
            if norm_diff.abs() <= norm_step {
                self.smoothed_norm_gain = target_norm;
            } else if norm_diff > 0.0 {
                self.smoothed_norm_gain += norm_step;
            } else {
                self.smoothed_norm_gain -= norm_step;
            }

            if self.phase == EnvelopePhase::Paused {
                frame[0] = 0.0;
                frame[1] = 0.0;
                self.eof_drain_frames = 0;
                continue;
            }

            // 起播静音预热前导帧：不消耗 PCM、不推进进度与渐强包络，让硬件/蓝牙稳定就绪后再出首音
            if self.lead_in_remaining_frames > 0 {
                frame[0] = 0.0;
                frame[1] = 0.0;
                self.lead_in_remaining_frames -= 1;
                continue;
            }

            let is_fading_out = self.phase == EnvelopePhase::FadingOut;
            self.advance_envelope_frame();

            if self.pcm_cons.occupied_len() >= STEREO_CHANNELS {
                self.eof_drain_frames = 0;
                let outro_gain = if outro_active {
                    let pos_ms = seek_offset_ms
                        .saturating_add(base_played_frames.saturating_add(played_now).saturating_mul(1_000) / sr_u64);
                    if pos_ms >= outro_start_ms {
                        let span = (outro_end_ms - outro_start_ms) as f32;
                        let t = ((pos_ms - outro_start_ms) as f32 / span).clamp(0.0, 1.0);
                        0.5 * (1.0 + (PI * t).cos())
                    } else {
                        1.0
                    }
                } else {
                    1.0
                };
                let combined_gain = self.envelope_gain * self.smoothed_volume * outro_gain;

                let l = self.pcm_cons.try_pop().unwrap_or(0.0);
                let r = self.pcm_cons.try_pop().unwrap_or(0.0);
                let (out_l, out_r) = if norm_enabled {
                    let total_gain = combined_gain * self.smoothed_norm_gain;
                    (
                        soft_limit_sample(l * total_gain),
                        soft_limit_sample(r * total_gain),
                    )
                } else if (self.smoothed_norm_gain - 1.0).abs() > f32::EPSILON {
                    // 关闭瞬间 ~150ms 平滑回落至 1.0，不经限幅器
                    let total_gain = combined_gain * self.smoothed_norm_gain;
                    (
                        (l * total_gain).clamp(-1.0, 1.0),
                        (r * total_gain).clamp(-1.0, 1.0),
                    )
                } else {
                    // 完全旁路：增益恒为 1.0 且不经限幅器，保证 WASAPI 独占 100% Bit-Perfect 直通
                    (
                        (l * combined_gain).clamp(-1.0, 1.0),
                        (r * combined_gain).clamp(-1.0, 1.0),
                    )
                };
                frame[0] = out_l;
                frame[1] = out_r;
                played_now += 1;
                // 非阻塞写入单声道混音至频谱环形队列（队列满直接丢弃，绝不阻塞回调）
                let _ = self.spec_prod.try_push((out_l + out_r) * 0.5);
            } else {
                frame[0] = 0.0;
                frame[1] = 0.0;
                // 仅在正常播放/渐强阶段且 ringbuf 彻底播空后再额外排空 ~200ms 硬件缓冲，绝不吞结尾
                if !is_fading_out && self.shared.decoder_eof.load(Ordering::Acquire) {
                    self.eof_drain_frames = self.eof_drain_frames.saturating_add(1);
                    if self.eof_drain_frames >= self.eof_drain_target_frames {
                        self.shared.playback_finished.store(true, Ordering::Release);
                    }
                }
            }
        }

        if played_now > 0 {
            self.shared
                .played_frames
                .fetch_add(played_now, Ordering::Relaxed);
            self.shared
                .cumulative_listened_frames
                .fetch_add(played_now, Ordering::Relaxed);
        }
    }
}

pub struct OpenedOutput {
    pub stream: OutputStreamHandle,
    pub actual_device_name: String,
    pub actual_sample_rate: u32,
    pub actual_bit_depth: Option<u8>,
    pub is_exclusive: bool,
    pub mode_label: String,
    pub fallback_reason: Option<String>,
}

pub enum OutputStreamHandle {
    Cpal(Stream),
    #[cfg(target_os = "windows")]
    WasapiExclusive(WasapiExclusiveHandle),
}

/// 枚举本机所有真实音频输出设备
pub fn enumerate_output_devices() -> Vec<AudioDeviceInfo> {
    let host = cpal::default_host();
    let default_name = host
        .default_output_device()
        .and_then(|d| d.name().ok());

    let mut devices = Vec::new();
    if let Ok(iter) = host.output_devices() {
        for dev in iter {
            if let Ok(name) = dev.name() {
                if !devices.iter().any(|d: &AudioDeviceInfo| d.name == name) {
                    let is_default = default_name.as_deref() == Some(name.as_str());
                    devices.push(AudioDeviceInfo { name, is_default });
                }
            }
        }
    }

    // 默认设备排在最前
    devices.sort_by(|a, b| b.is_default.cmp(&a.is_default).then_with(|| a.name.cmp(&b.name)));
    devices
}

/// 预先协商当前配置下的实际输出采样率（用于提前构造匹配容量的 ringbuf 与重采样器）
pub fn probe_output_target(
    preferred_device: Option<&str>,
    exclusive_requested: bool,
    source_sample_rate: u32,
) -> (u32, bool) {
    #[cfg(target_os = "windows")]
    if exclusive_requested {
        if let Ok(rate) = wasapi_exclusive::probe_exclusive_rate(preferred_device, source_sample_rate)
        {
            return (rate, true);
        }
    }

    #[cfg(not(target_os = "windows"))]
    let _ = (exclusive_requested, source_sample_rate);

    let host = cpal::default_host();
    if let Some(device) = find_cpal_device(&host, preferred_device) {
        if let Ok(cfg) = device.default_output_config() {
            return (cfg.sample_rate().0, false);
        }
    }
    (48_000, false)
}

/// 打开音频输出流：Windows 下开启独占模式时优先尝试 WASAPI Exclusive，不支持时优雅回退至 cpal 共享模式
pub fn open_output_stream(
    preferred_device: Option<&str>,
    exclusive_requested: bool,
    source_sample_rate: u32,
    shared: Arc<AudioRtShared>,
    pcm_cons: HeapCons<f32>,
    spec_prod: HeapProd<f32>,
) -> Result<OpenedOutput, String> {
    #[cfg(target_os = "windows")]
    let mut fallback_reason: Option<String> = None;

    #[cfg(not(target_os = "windows"))]
    let fallback_reason: Option<String> = if exclusive_requested {
        Some("当前操作系统不支持 Windows WASAPI 独占模式，已使用共享模式".to_string())
    } else {
        None
    };

    #[cfg(target_os = "windows")]
    let (pcm_cons, spec_prod) = if exclusive_requested {
        match wasapi_exclusive::open_exclusive_stream(
            preferred_device,
            source_sample_rate,
            shared.clone(),
            pcm_cons,
            spec_prod,
        ) {
            Ok(opened) => return Ok(opened),
            Err((reason, returned_cons, returned_prod)) => {
                fallback_reason = Some(reason);
                (returned_cons, returned_prod)
            }
        }
    } else {
        (pcm_cons, spec_prod)
    };

    #[cfg(not(target_os = "windows"))]
    let _ = source_sample_rate;

    open_cpal_shared_stream(preferred_device, shared, pcm_cons, spec_prod, fallback_reason)
}

fn find_cpal_device(host: &cpal::Host, preferred_device: Option<&str>) -> Option<cpal::Device> {
    if let Some(target_name) = preferred_device {
        if let Ok(mut devices) = host.output_devices() {
            if let Some(found) = devices.find(|d| d.name().ok().as_deref() == Some(target_name)) {
                return Some(found);
            }
        }
    }
    host.default_output_device()
}

fn open_cpal_shared_stream(
    preferred_device: Option<&str>,
    shared: Arc<AudioRtShared>,
    pcm_cons: HeapCons<f32>,
    spec_prod: HeapProd<f32>,
    fallback_reason: Option<String>,
) -> Result<OpenedOutput, String> {
    let host = cpal::default_host();
    let device = find_cpal_device(&host, preferred_device)
        .ok_or_else(|| "未检测到可用的音频输出设备".to_string())?;

    let actual_device_name = device
        .name()
        .unwrap_or_else(|_| "系统默认输出设备".to_string());

    let default_cfg: SupportedStreamConfig = device
        .default_output_config()
        .map_err(|err| format!("获取音频设备默认配置失败: {err}"))?;

    let sample_rate = default_cfg.sample_rate().0;
    let out_channels = default_cfg.channels() as usize;
    let sample_format = default_cfg.sample_format();
    let stream_cfg: StreamConfig = default_cfg.into();

    shared.mark_output_opened(sample_rate);
    let shared_for_err = shared.clone();
    let mut kernel = RtRenderKernel::new(shared, pcm_cons, spec_prod, sample_rate);

    // 预分配栈上/回调内固定容量零分配暂存（最大 8192 立体声帧，绝不动态扩容）
    let mut stereo_scratch = vec![0.0f32; 8192 * STEREO_CHANNELS];

    let err_fn = move |err| {
        shared_for_err.output_alive.store(false, Ordering::Release);
        eprintln!("[audio/cpal] output stream error (marked dead for watchdog): {err}");
    };

    let stream = match sample_format {
        SampleFormat::F32 => device.build_output_stream(
            &stream_cfg,
            move |data: &mut [f32], _| {
                write_cpal_buffer(data, out_channels, &mut kernel, &mut stereo_scratch, |s| s);
            },
            err_fn,
            None,
        ),
        SampleFormat::I16 => device.build_output_stream(
            &stream_cfg,
            move |data: &mut [i16], _| {
                write_cpal_buffer(data, out_channels, &mut kernel, &mut stereo_scratch, |s| {
                    (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16
                });
            },
            err_fn,
            None,
        ),
        SampleFormat::U16 => device.build_output_stream(
            &stream_cfg,
            move |data: &mut [u16], _| {
                write_cpal_buffer(data, out_channels, &mut kernel, &mut stereo_scratch, |s| {
                    ((s.clamp(-1.0, 1.0) * 0.5 + 0.5) * u16::MAX as f32) as u16
                });
            },
            err_fn,
            None,
        ),
        other => {
            return Err(format!("暂不支持该共享模式设备采样格式: {other:?}"));
        }
    }
    .map_err(|err| format!("创建共享音频输出流失败: {err}"))?;

    stream
        .play()
        .map_err(|err| format!("启动音频输出流失败: {err}"))?;

    let mode_label = if cfg!(target_os = "windows") {
        "WASAPI 共享".to_string()
    } else {
        "共享模式".to_string()
    };

    Ok(OpenedOutput {
        stream: OutputStreamHandle::Cpal(stream),
        actual_device_name,
        actual_sample_rate: sample_rate,
        actual_bit_depth: match sample_format {
            SampleFormat::F32 => Some(32),
            SampleFormat::I16 | SampleFormat::U16 => Some(16),
            _ => None,
        },
        is_exclusive: false,
        mode_label,
        fallback_reason,
    })
}

/// 零分配填充 cpal 硬件输出缓冲（支持 1 声道、2 声道及多声道输出设备）
#[inline]
fn write_cpal_buffer<T, F>(
    data: &mut [T],
    out_channels: usize,
    kernel: &mut RtRenderKernel,
    stereo_scratch: &mut [f32],
    convert: F,
) where
    T: Copy,
    F: Fn(f32) -> T,
{
    if out_channels == 0 {
        return;
    }

    let total_frames = data.len() / out_channels;
    let max_chunk_frames = stereo_scratch.len() / STEREO_CHANNELS;
    let mut rendered_frames = 0;

    while rendered_frames < total_frames {
        let frames = (total_frames - rendered_frames).min(max_chunk_frames);
        let stereo_slice = &mut stereo_scratch[..frames * STEREO_CHANNELS];
        kernel.render_stereo_f32(stereo_slice);

        let dst_start = rendered_frames * out_channels;
        let dst_slice = &mut data[dst_start..dst_start + frames * out_channels];

        match out_channels {
            2 => {
                for (dst, &src) in dst_slice.iter_mut().zip(stereo_slice.iter()) {
                    *dst = convert(src);
                }
            }
            1 => {
                for (dst, &[l, r]) in dst_slice.iter_mut().zip(stereo_slice.as_chunks::<2>().0) {
                    *dst = convert((l + r) * 0.5);
                }
            }
            ch => {
                for (dst_frame, &[l, r]) in dst_slice
                    .chunks_exact_mut(ch)
                    .zip(stereo_slice.as_chunks::<2>().0)
                {
                    dst_frame[0] = convert(l);
                    dst_frame[1] = convert(r);
                    let zero = convert(0.0);
                    for extra in dst_frame.iter_mut().skip(2) {
                        *extra = zero;
                    }
                }
            }
        }

        rendered_frames += frames;
    }
}

#[cfg(target_os = "windows")]
pub struct WasapiExclusiveHandle {
    stop_flag: Arc<AtomicBool>,
    join_handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "windows")]
impl Drop for WasapiExclusiveHandle {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(target_os = "windows")]
mod wasapi_exclusive {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::sync::Arc;

    use ringbuf::{HeapCons, HeapProd};
    use wasapi::{
        get_default_device, initialize_mta, Device, DeviceCollection, Direction, SampleType,
        StreamMode, WaveFormat,
    };

    use super::{
        AudioRtShared, OpenedOutput, OutputStreamHandle, RtRenderKernel, WasapiExclusiveHandle,
        STEREO_CHANNELS,
    };

    #[derive(Debug, Clone, Copy)]
    enum ExclusiveEncoding {
        Float32,
        Int32,
        Int16,
    }

    struct NegotiatedFormat {
        wave_fmt: WaveFormat,
        encoding: ExclusiveEncoding,
        sample_rate: u32,
        bit_depth: u8,
    }

    pub fn probe_exclusive_rate(
        preferred_device: Option<&str>,
        source_sample_rate: u32,
    ) -> Result<u32, String> {
        let preferred = preferred_device.map(|s| s.to_string());
        // 在独立 MTA 线程中探测，避免与 Tauri/WebView2 主线程 STA COM 模型冲突
        std::thread::spawn(move || {
            let _ = initialize_mta();
            let device = select_wasapi_device(preferred.as_deref())?;
            let client = device
                .get_iaudioclient()
                .map_err(|e| format!("无法获取 WASAPI AudioClient: {e}"))?;
            let negotiated = negotiate_exclusive_format(&client, source_sample_rate)?;
            Ok(negotiated.sample_rate)
        })
        .join()
        .map_err(|_| "WASAPI 独占探测线程异常终止".to_string())?
    }

    pub fn open_exclusive_stream(
        preferred_device: Option<&str>,
        source_sample_rate: u32,
        shared: Arc<AudioRtShared>,
        pcm_cons: HeapCons<f32>,
        spec_prod: HeapProd<f32>,
    ) -> Result<OpenedOutput, (String, HeapCons<f32>, HeapProd<f32>)> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = stop_flag.clone();
        let preferred_owned = preferred_device.map(|s| s.to_string());

        type InitResult = Result<
            (String, u32, u8),
            (String, HeapCons<f32>, HeapProd<f32>),
        >;

        let (init_tx, init_rx) = mpsc::sync_channel::<InitResult>(1);
        let (buf_tx, buf_rx) = mpsc::sync_channel::<(HeapCons<f32>, HeapProd<f32>)>(1);

        let join_handle = match std::thread::Builder::new()
            .name("wasapi-exclusive-render".into())
            .spawn(move || {
                let Ok((pcm_cons, spec_prod)) = buf_rx.recv() else {
                    return;
                };
                let _ = initialize_mta();

                let setup_res = (|| -> Result<_, String> {
                    let device = select_wasapi_device(preferred_owned.as_deref())?;
                    let device_name = device
                        .get_friendlyname()
                        .unwrap_or_else(|_| "Windows 音频设备".to_string());
                    let mut audio_client = device
                        .get_iaudioclient()
                        .map_err(|e| format!("初始化 WASAPI 设备客户端失败: {e}"))?;

                    let negotiated = negotiate_exclusive_format(&audio_client, source_sample_rate)?;
                    let (default_period, _) = audio_client
                        .get_device_period()
                        .map_err(|e| format!("读取设备周期失败: {e}"))?;
                    let aligned_period = audio_client
                        .calculate_aligned_period_near(
                            default_period,
                            Some(128),
                            &negotiated.wave_fmt,
                        )
                        .unwrap_or(default_period);

                    let stream_mode = StreamMode::EventsExclusive {
                        period_hns: aligned_period,
                    };
                    audio_client
                        .initialize_client(&negotiated.wave_fmt, &Direction::Render, &stream_mode)
                        .map_err(|e| format!("该设备拒绝 WASAPI 独占模式初始化（{e}），已自动回退共享模式"))?;

                    let h_event = audio_client
                        .set_get_eventhandle()
                        .map_err(|e| format!("注册 WASAPI 事件句柄失败（{e}），已自动回退共享模式"))?;
                    let render_client = audio_client
                        .get_audiorenderclient()
                        .map_err(|e| format!("获取 WASAPI 渲染客户端失败（{e}），已自动回退共享模式"))?;
                    let buffer_frames = audio_client
                        .get_buffer_size()
                        .map_err(|e| format!("获取独占缓冲区大小失败: {e}"))?
                        as usize;

                    Ok((
                        device_name,
                        negotiated,
                        audio_client,
                        h_event,
                        render_client,
                        buffer_frames,
                    ))
                })();

                let (
                    device_name,
                    negotiated,
                    audio_client,
                    h_event,
                    render_client,
                    buffer_frames,
                ) = match setup_res {
                    Ok(ok) => ok,
                    Err(reason) => {
                        let _ = init_tx.send(Err((reason, pcm_cons, spec_prod)));
                        return;
                    }
                };

                let block_align = negotiated.wave_fmt.get_blockalign() as usize;
                let max_frames = buffer_frames.max(256);
                let mut f32_scratch = vec![0.0f32; max_frames * STEREO_CHANNELS];
                let mut byte_scratch = vec![0u8; max_frames * block_align];

                // 启动前先写入一帧静音预热，符合 WASAPI 事件驱动规范
                if let Err(err) = render_client.write_to_device(
                    buffer_frames,
                    &byte_scratch[..buffer_frames * block_align],
                    None,
                ) {
                    let _ = init_tx.send(Err((
                        format!("WASAPI 独占缓冲预热失败（{err}），已自动回退共享模式"),
                        pcm_cons,
                        spec_prod,
                    )));
                    return;
                }

                if let Err(err) = audio_client.start_stream() {
                    let _ = init_tx.send(Err((
                        format!("启动 WASAPI 独占流失败（{err}），已自动回退共享模式"),
                        pcm_cons,
                        spec_prod,
                    )));
                    return;
                }

                shared.mark_output_opened(negotiated.sample_rate);
                let shared_for_loop = shared.clone();
                let mut kernel =
                    RtRenderKernel::new(shared, pcm_cons, spec_prod, negotiated.sample_rate);

                let _ = init_tx.send(Ok((
                    device_name,
                    negotiated.sample_rate,
                    negotiated.bit_depth,
                )));

                // 实时事件驱动渲染主循环（零锁、零堆分配）
                let mut exited_with_error = false;
                while !stop_clone.load(Ordering::Acquire) {
                    match h_event.wait_for_event(60) {
                        Ok(()) => {
                            if stop_clone.load(Ordering::Acquire) {
                                break;
                            }
                            let avail = match audio_client.get_available_space_in_frames() {
                                Ok(f) => (f as usize).min(max_frames),
                                Err(_) => {
                                    exited_with_error = true;
                                    break;
                                }
                            };
                            if avail == 0 {
                                continue;
                            }

                            let f32_slice = &mut f32_scratch[..avail * STEREO_CHANNELS];
                            kernel.render_stereo_f32(f32_slice);

                            let out_bytes = &mut byte_scratch[..avail * block_align];
                            encode_f32_to_pcm_bytes(f32_slice, out_bytes, negotiated.encoding);

                            if render_client.write_to_device(avail, out_bytes, None).is_err() {
                                exited_with_error = true;
                                break;
                            }
                        }
                        Err(wasapi::WasapiError::EventTimeout) => continue,
                        Err(_) => {
                            exited_with_error = true;
                            break;
                        }
                    }
                }

                if exited_with_error {
                    shared_for_loop.output_alive.store(false, Ordering::Release);
                }
                let _ = audio_client.stop_stream();
            }) {
            Ok(h) => h,
            Err(err) => {
                return Err((
                    format!("创建 WASAPI 独占线程失败: {err}"),
                    pcm_cons,
                    spec_prod,
                ));
            }
        };

        let _ = buf_tx.send((pcm_cons, spec_prod));

        match init_rx.recv() {
            Ok(Ok((actual_device_name, actual_sample_rate, actual_bit_depth))) => {
                Ok(OpenedOutput {
                    stream: OutputStreamHandle::WasapiExclusive(WasapiExclusiveHandle {
                        stop_flag,
                        join_handle: Some(join_handle),
                    }),
                    actual_device_name,
                    actual_sample_rate,
                    actual_bit_depth: Some(actual_bit_depth),
                    is_exclusive: true,
                    mode_label: "WASAPI 独占".to_string(),
                    fallback_reason: None,
                })
            }
            Ok(Err((reason, returned_cons, returned_prod))) => {
                let _ = join_handle.join();
                Err((reason, returned_cons, returned_prod))
            }
            Err(_) => {
                let _ = join_handle.join();
                unreachable!("wasapi init channel dropped before reply");
            }
        }
    }

    fn select_wasapi_device(preferred_name: Option<&str>) -> Result<Device, String> {
        if let Some(target) = preferred_name {
            if let Ok(collection) = DeviceCollection::new(&Direction::Render) {
                let count = collection.get_nbr_devices().unwrap_or(0);
                for idx in 0..count {
                    if let Ok(dev) = collection.get_device_at_index(idx) {
                        if dev.get_friendlyname().ok().as_deref() == Some(target) {
                            return Ok(dev);
                        }
                    }
                }
            }
        }
        get_default_device(&Direction::Render)
            .map_err(|e| format!("未找到默认 Windows 渲染设备: {e}"))
    }

    fn negotiate_exclusive_format(
        audio_client: &wasapi::AudioClient,
        source_sample_rate: u32,
    ) -> Result<NegotiatedFormat, String> {
        // 优先尝试源文件原生采样率（Bit-Perfect），其次尝试通用硬件采样率
        let mut candidate_rates = Vec::with_capacity(3);
        if source_sample_rate > 0 {
            candidate_rates.push(source_sample_rate);
        }
        if !candidate_rates.contains(&48_000) {
            candidate_rates.push(48_000);
        }
        if !candidate_rates.contains(&44_100) {
            candidate_rates.push(44_100);
        }

        let specs: &[(usize, usize, SampleType, ExclusiveEncoding, u8)] = &[
            (32, 32, SampleType::Float, ExclusiveEncoding::Float32, 32),
            (32, 24, SampleType::Int, ExclusiveEncoding::Int32, 24),
            (32, 32, SampleType::Int, ExclusiveEncoding::Int32, 32),
            (16, 16, SampleType::Int, ExclusiveEncoding::Int16, 16),
        ];

        for rate in candidate_rates {
            for &(store_bits, valid_bits, ref sample_type, encoding, bit_depth) in specs {
                let candidate = WaveFormat::new(
                    store_bits,
                    valid_bits,
                    sample_type,
                    rate as usize,
                    STEREO_CHANNELS,
                    None,
                );
                if let Ok(accepted) = audio_client.is_supported_exclusive_with_quirks(&candidate) {
                    return Ok(NegotiatedFormat {
                        wave_fmt: accepted,
                        encoding,
                        sample_rate: rate,
                        bit_depth,
                    });
                }
            }
        }

        Err("当前输出设备不支持 WASAPI 独占模式或该采样率，已自动回退共享模式".to_string())
    }

    #[inline]
    fn encode_f32_to_pcm_bytes(src: &[f32], dst: &mut [u8], encoding: ExclusiveEncoding) {
        match encoding {
            ExclusiveEncoding::Float32 => {
                for (chunk, &s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.iter()) {
                    *chunk = s.clamp(-1.0, 1.0).to_le_bytes();
                }
            }
            ExclusiveEncoding::Int32 => {
                for (chunk, &s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.iter()) {
                    let scaled = (s.clamp(-1.0, 1.0) as f64 * i32::MAX as f64) as i32;
                    *chunk = scaled.to_le_bytes();
                }
            }
            ExclusiveEncoding::Int16 => {
                for (chunk, &s) in dst.as_chunks_mut::<2>().0.iter_mut().zip(src.iter()) {
                    let scaled = (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                    *chunk = scaled.to_le_bytes();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ringbuf::traits::Split;
    use ringbuf::HeapRb;

    fn make_test_kernel(sr: u32) -> (Arc<AudioRtShared>, ringbuf::HeapProd<f32>, RtRenderKernel) {
        let shared = Arc::new(AudioRtShared::new(1.0));
        shared.mark_output_opened(sr);
        let (pcm_prod, pcm_cons) = HeapRb::<f32>::new(sr as usize * 4).split();
        let (spec_prod, _spec_cons) = HeapRb::<f32>::new(1024).split();
        let kernel = RtRenderKernel::new(shared.clone(), pcm_cons, spec_prod, sr);
        (shared, pcm_prod, kernel)
    }

    #[test]
    fn cosine_fade_in_out_and_mid_reversal_are_continuous() {
        let sr = 10_000u32;
        let (shared, mut prod, mut kernel) = make_test_kernel(sr);
        // 推入恒定 1.0 测试信号，使输出幅度直接等于瞬时增益
        let ones = vec![1.0f32; sr as usize * 2];
        let _ = prod.push_slice(&ones);

        // 1. 起播 250ms 余弦渐强（2500 帧）
        shared.request_play(FADE_IN_PLAY_MS);
        let mut buf_in = vec![0.0f32; 2500 * 2];
        kernel.render_stereo_f32(&mut buf_in);
        let first_in = buf_in[0];
        let mid_in = buf_in[1250 * 2];
        let end_in = buf_in[2499 * 2];
        assert!(first_in < 0.01, "fade-in should start near 0, got {first_in}");
        assert!(
            (mid_in - 0.5).abs() < 0.02,
            "cosine fade-in midpoint should be ~0.5, got {mid_in}"
        );
        assert!(
            (end_in - 1.0).abs() < 0.01,
            "fade-in should finish at 1.0, got {end_in}"
        );

        // 2. 暂停 280ms 余弦渐弱（2800 帧），先渲染一半（1400 帧 -> 增益约 0.5）
        shared.request_pause(FADE_OUT_PAUSE_MS);
        let mut buf_half_out = vec![0.0f32; 1400 * 2];
        kernel.render_stereo_f32(&mut buf_half_out);
        let mid_out = buf_half_out[1399 * 2];
        assert!(
            (mid_out - 0.5).abs() < 0.03,
            "halfway through 280ms cosine fade-out should be ~0.5, got {mid_out}"
        );

        // 3. 在渐弱中途立刻恢复播放：必须从当前瞬时增益无缝平滑上升，绝无阶跃跳变
        shared.request_play(FADE_IN_PLAY_MS);
        let mut buf_rev = vec![0.0f32; 1600 * 2];
        kernel.render_stereo_f32(&mut buf_rev);
        let first_rev = buf_rev[0];
        assert!(
            (first_rev - mid_out).abs() < 0.02,
            "mid-fade reversal must be continuous (prev={mid_out}, next={first_rev})"
        );
        assert!(
            (buf_rev[1599 * 2] - 1.0).abs() < 0.01,
            "reversed fade-in should smoothly return to 1.0"
        );

        // 4. 完整 280ms 渐弱到 0 后进入 Paused，停止消耗 ringbuf 并冻结 played_frames
        let _ = prod.push_slice(&vec![1.0f32; 8000]);
        shared.request_pause(FADE_OUT_PAUSE_MS);
        let mut buf_full_out = vec![0.0f32; 2800 * 2];
        kernel.render_stereo_f32(&mut buf_full_out);
        assert!(buf_full_out[2799 * 2] <= 0.001);

        let frames_after_fade = shared.played_frames.load(Ordering::Relaxed);
        let mut buf_paused = vec![0.0f32; 512 * 2];
        kernel.render_stereo_f32(&mut buf_paused);
        assert!(buf_paused.iter().all(|&s| s == 0.0));
        assert_eq!(
            shared.played_frames.load(Ordering::Relaxed),
            frames_after_fade,
            "played_frames must freeze once cosine fade-out completes"
        );
    }

    #[test]
    fn generation_flush_drains_ringbuf_even_while_paused_or_fading_out_and_resumes_cleanly() {
        let sr = 10_000u32;
        let (shared, mut prod, mut kernel) = make_test_kernel(sr);

        // 1. 暂停状态下推入旧残留样本，递增 generation 后回调开头必须无条件清空 ringbuf
        let stale = vec![0.25f32; 2000];
        let _ = prod.push_slice(&stale);
        assert_eq!(prod.occupied_len(), 2000);

        shared.bump_generation();
        let mut silence = vec![0.0f32; 256 * 2];
        kernel.render_stereo_f32(&mut silence);
        assert_eq!(
            prod.occupied_len(),
            0,
            "ringbuf must be unconditionally flushed on generation bump even while Paused"
        );
        assert!(silence.iter().all(|&s| s == 0.0));

        // 2. 渐弱（FadingOut）途中触发 Seek（request_play(FADE_IN_SEEK_MS) + bump_generation）：
        // 必须立刻清空旧帧、摆脱 FadingOut，并以短促渐强稳定恢复新样本输出
        let _ = prod.push_slice(&vec![0.5f32; 4000]);
        shared.request_play(0);
        let mut play_buf = vec![0.0f32; 128 * 2];
        kernel.render_stereo_f32(&mut play_buf);

        shared.request_pause(FADE_OUT_PAUSE_MS);
        let mut fading_buf = vec![0.0f32; 256 * 2];
        kernel.render_stereo_f32(&mut fading_buf);
        assert!(shared.is_fading_out.load(Ordering::Acquire));

        // 模拟 Seek：安全顺序 reset_playback_counters -> request_play(FADE_IN_SEEK_MS) -> bump_generation
        shared.reset_playback_counters();
        shared.request_play(FADE_IN_SEEK_MS);
        shared.bump_generation();

        // 第一次回调清空全部旧样本并进入 FadingIn（此时即使 ringbuf 暂空也绝不卡死或误标 EOF）
        let mut post_flush = vec![0.0f32; 64 * 2];
        kernel.render_stereo_f32(&mut post_flush);
        assert_eq!(prod.occupied_len(), 0);
        assert!(!shared.is_fading_out.load(Ordering::Acquire));
        assert!(!shared.playback_finished.load(Ordering::Acquire));

        // 推入 Seek 后的新样本（幅值 1.0），确认正常渐强并输出非零新声音
        let _ = prod.push_slice(&vec![1.0f32; 2000]);
        let mut resumed = vec![0.0f32; 600 * 2];
        kernel.render_stereo_f32(&mut resumed);
        assert!(
            resumed[599 * 2] > 0.95,
            "playback must recover to full gain after seek during fade-out, got {}",
            resumed[599 * 2]
        );
    }

    #[test]
    fn loudness_norm_bypasses_when_disabled_and_smoothly_limits_when_enabled() {
        let sr = 10_000u32;
        let (shared, mut prod, mut kernel) = make_test_kernel(sr);

        // 1. 关闭响度均衡时：输入 0.95（高于 0.891 限幅阈值）必须完全直通 0.95，不经过限幅器
        shared.set_loudness_norm(false, 2.5);
        shared.request_play(0);
        let _ = prod.push_slice(&vec![0.95f32; 256 * 2]);
        let mut bypass_buf = vec![0.0f32; 256 * 2];
        kernel.render_stereo_f32(&mut bypass_buf);
        assert!(
            (bypass_buf[200 * 2] - 0.95).abs() < 1e-6,
            "disabled loudness norm must bit-perfectly bypass soft limiter, got {}",
            bypass_buf[200 * 2]
        );

        // 2. 开启响度均衡并设置高增益（2.0x）：增益平滑爬坡，且任何输出样本严格落在 ±1.0 以内
        shared.set_loudness_norm(true, 2.0);
        let _ = prod.push_slice(&vec![0.80f32; 2000 * 2]);
        let mut active_buf = vec![0.0f32; 2000 * 2];
        kernel.render_stereo_f32(&mut active_buf);
        for &s in &active_buf {
            assert!(
                s.abs() <= 0.9801 && s.abs() < 1.0,
                "soft limiter must never clip beyond unity, got {s}"
            );
        }
        // 前段应平稳抬升而非瞬间跳变，尾段经软限幅压在 (0.891, 0.98] 区间
        assert!(active_buf[0] < 0.85, "gain ramp should start smoothly");
        assert!(
            active_buf[1999 * 2] > 0.95 && active_buf[1999 * 2] <= 0.98,
            "boosted output should be softly limited below 0.98, got {}",
            active_buf[1999 * 2]
        );
    }

    #[test]
    fn lead_in_silence_preserves_first_sample_and_eof_waits_200ms_hardware_drain() {
        let sr = 10_000u32;
        let (shared, mut prod, mut kernel) = make_test_kernel(sr);

        // 1. 预置 120ms 静音前导（1200 帧）并触发切歌 generation
        shared.set_lead_in_ms(TRACK_LEAD_IN_SILENCE_MS);
        shared.request_play(0);
        shared.bump_generation();

        // 先执行一次空回调消耗 generation 切换，再推入 500 帧有效音频（幅值 0.75）
        let mut init_buf = vec![0.0f32; 100 * 2];
        kernel.render_stereo_f32(&mut init_buf);
        assert!(init_buf.iter().all(|&s| s == 0.0));
        assert_eq!(shared.played_frames.load(Ordering::Relaxed), 0);

        let _ = prod.push_slice(&vec![0.75f32; 500 * 2]);
        // 再渲染剩余 1100 帧静音前导：PCM 必须一帧都不被消耗
        let mut lead_buf = vec![0.0f32; 1100 * 2];
        kernel.render_stereo_f32(&mut lead_buf);
        assert!(lead_buf.iter().all(|&s| s == 0.0));
        assert_eq!(
            prod.occupied_len(),
            500 * 2,
            "lead-in silence must not drop or consume any leading PCM frames"
        );

        // 2. 紧接着渲染 500 帧有效音频 + 标记 decoder_eof：全部 500 帧必须原样完整播完且尚未触发 playback_finished
        shared.decoder_eof.store(true, Ordering::Release);
        let mut body_buf = vec![0.0f32; 500 * 2];
        kernel.render_stereo_f32(&mut body_buf);
        assert!((body_buf[0] - 0.75).abs() < 1e-5);
        assert!((body_buf[499 * 2] - 0.75).abs() < 1e-5);
        assert_eq!(prod.occupied_len(), 0);
        assert!(
            !shared.playback_finished.load(Ordering::Acquire),
            "EOF must not fire immediately upon ringbuf empty before 200ms hardware drain"
        );

        // 3. 排空 100ms（1000 帧 < 2000 帧目标）仍未提前切歌
        let mut half_drain = vec![0.0f32; 1000 * 2];
        kernel.render_stereo_f32(&mut half_drain);
        assert!(!shared.playback_finished.load(Ordering::Acquire));

        // 4. 补满 200ms 硬件缓冲排空（再渲染 1000 帧）后准确置位 playback_finished
        let mut full_drain = vec![0.0f32; 1000 * 2];
        kernel.render_stereo_f32(&mut full_drain);
        assert!(shared.playback_finished.load(Ordering::Acquire));
    }
}
