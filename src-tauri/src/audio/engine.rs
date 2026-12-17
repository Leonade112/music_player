//! 纯 Rust 音频播放引擎总控（控制分发 + 解码/重采样线程 + 遥测/FFT 频谱线程）。
//!
//! 线程与通信架构：
//! 1. `AppState` / Commands -> `AudioEngineHandle` -> `crossbeam_channel` 无阻塞控制通道；
//! 2. `audio-decoder-engine` 线程：独占持有 `ActiveDecoder`、`AdaptiveResampler`、`OutputStreamHandle` 与 `HeapProd<f32>`；
//! 3. 实时音频回调线程（`cpal` 或 `wasapi`）：无锁消费 `HeapCons<f32>`，推送 `HeapProd<f32>` 到频谱通道；
//! 4. `audio-telemetry-fft` 线程（~33 FPS）：
//!    - 检测曲目 EOF 并触发自动切歌；
//!    - 若主 WebView 窗口已销毁（后台托盘模式），直接跳过 FFT 与事件广播，保持极低 CPU；
//!    - 若主窗口存活，每 ~80ms 推送精确 `app://playback-tick`（基于 `seek_offset_ms + played_frames`），
//!      每 ~30ms 推送 Hann 窗 `rustfft` 频谱帧 `app://spectrum-frame`。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::audio::decoder::{ActiveDecoder, AdaptiveResampler};
use crate::audio::loudness::{
    compute_norm_linear_gain, linear_to_db, LoudnessAnalyzer, LoudnessNormConfig,
    DEFAULT_TARGET_LUFS,
};
use crate::audio::output::{
    enumerate_output_devices, open_output_stream, probe_output_target, AudioDeviceInfo,
    AudioRtShared, OutputStreamHandle, TrackFadeConfig, FADE_IN_PLAY_MS, FADE_IN_SEEK_MS,
    FADE_OUT_PAUSE_MS, TRACK_LEAD_IN_SILENCE_MS,
};
use crate::audio::source::{AudioSource, ProgressiveCacheHandle, SEEK_INTERRUPTED_MARKER};
use crate::audio::spectrum::{SpectrumAnalyzer, SPECTRUM_BANDS};
use crate::core::state::{AppState, PlaybackTickPayload, SpectrumFramePayload};
use crate::storage::db::StorageDb;

const SPECTRUM_RB_CAPACITY: usize = 4096;
const TELEMETRY_INTERVAL_MS: u64 = 30;
const TICK_EMIT_INTERVAL_MS: u64 = 80;
const TRAY_POLL_INTERVAL_MS: u64 = 120;
const WATCHDOG_CHECK_INTERVAL: Duration = Duration::from_millis(250);
const WATCHDOG_HEARTBEAT_STALL_MS: u64 = 1_500;
const WATCHDOG_REBUILD_COOLDOWN: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioOutputConfig {
    /// `None` 表示跟随系统默认输出设备
    pub device_name: Option<String>,
    /// Windows 下是否启用 WASAPI 独占模式（Bit-Perfect）
    pub exclusive_mode: bool,
}

/// 实时音频管线状态（供前端“音频输出设置”展示真实模式、采样率与重采样状态）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioPipelineInfo {
    pub requested_device: Option<String>,
    pub active_device: String,
    pub exclusive_requested: bool,
    pub is_exclusive_active: bool,
    pub mode_label: String,
    pub format_label: String,
    pub source_sample_rate: u32,
    pub output_sample_rate: u32,
    pub bit_depth: Option<u8>,
    pub resampled: bool,
    pub fallback_reason: Option<String>,
    pub last_error: Option<String>,
    pub loudness_norm_enabled: bool,
    pub loudness_target_lufs: f32,
    pub norm_gain_db: Option<f32>,
    /// `"off"` | `"official"` | `"cached"` | `"tag"` | `"live"`
    pub norm_source: String,
}

impl Default for AudioPipelineInfo {
    fn default() -> Self {
        Self {
            requested_device: None,
            active_device: "系统默认".to_string(),
            exclusive_requested: false,
            is_exclusive_active: false,
            mode_label: if cfg!(target_os = "windows") {
                "WASAPI 共享".to_string()
            } else {
                "共享模式".to_string()
            },
            format_label: "待机".to_string(),
            source_sample_rate: 0,
            output_sample_rate: 48_000,
            bit_depth: None,
            resampled: false,
            fallback_reason: None,
            last_error: None,
            loudness_norm_enabled: false,
            loudness_target_lufs: DEFAULT_TARGET_LUFS,
            norm_gain_db: None,
            norm_source: "off".to_string(),
        }
    }
}

pub enum EngineCommand {
    LoadAndPlay {
        source: AudioSource,
        track_id: String,
        start_playing: bool,
        seq: u64,
        official_loudness: Option<(f32, f32)>,
        fade_out_previous: bool,
    },
    Play,
    Pause,
    Seek {
        position_ms: u64,
        seq: u64,
        seek_gen: u64,
    },
    SetVolume(f32),
    SetOutputConfig(AudioOutputConfig),
    SetLoudnessConfig(LoudnessNormConfig),
    SetTrackFadeConfig(TrackFadeConfig),
    UpdateTrackOfficialLoudness {
        track_id: String,
        integrated_lufs: f32,
        sample_peak: f32,
    },
    ResetEngine,
    Stop {
        seq: u64,
    },
    Shutdown,
}

struct SharedTiming {
    /// 单调递增进度代际号：每次 Seek / LoadAndPlay / Stop 在命令受理瞬间同步递增
    position_seq: AtomicU64,
    /// 挂起标记：命令已受理但解码线程尚未完成 Seek/Load 重置期间为 true
    pending_active: AtomicBool,
    /// 挂起期间稳定对外呈现的目标进度（Seek 为目标毫秒，LoadAndPlay 为 0）
    pending_position_ms: AtomicU64,
    seek_offset_ms: AtomicU64,
    duration_ms: AtomicU64,
}

impl SharedTiming {
    fn new() -> Self {
        Self {
            position_seq: AtomicU64::new(1),
            pending_active: AtomicBool::new(false),
            pending_position_ms: AtomicU64::new(0),
            seek_offset_ms: AtomicU64::new(0),
            duration_ms: AtomicU64::new(0),
        }
    }

    /// 同步预置新代际与目标进度：确保在解码线程实际执行前，遥测线程与快照绝不再读出旧进度
    fn begin_pending(&self, target_ms: u64) -> u64 {
        self.pending_position_ms.store(target_ms, Ordering::Release);
        self.pending_active.store(true, Ordering::Release);
        self.position_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// 解码线程完成对应代际的 Seek/Load 后调用；若期间已有更新代际到达则保持挂起
    fn finish_pending(&self, seq: u64, actual_offset_ms: u64) {
        self.seek_offset_ms.store(actual_offset_ms, Ordering::Release);
        if self.position_seq.load(Ordering::Acquire) == seq {
            self.pending_active.store(false, Ordering::Release);
        }
    }

    /// 无锁一致读取当前 `(position_ms, seq)`，杜绝 Seek/切歌瞬间读到旧帧位置
    fn read_position_with_seq(&self, rt_shared: &AudioRtShared) -> (u64, u64) {
        loop {
            let seq_before = self.position_seq.load(Ordering::Acquire);
            let duration = self.duration_ms.load(Ordering::Acquire);

            if self.pending_active.load(Ordering::Acquire) {
                let pending = self.pending_position_ms.load(Ordering::Acquire);
                let seq_after = self.position_seq.load(Ordering::Acquire);
                if seq_before == seq_after {
                    let clamped = if duration > 0 {
                        pending.min(duration)
                    } else {
                        pending
                    };
                    return (clamped, seq_before);
                }
                continue;
            }

            let offset = self.seek_offset_ms.load(Ordering::Acquire);
            let played_frames = rt_shared.played_frames.load(Ordering::Relaxed);
            let sr = u64::from(rt_shared.sample_rate.load(Ordering::Acquire).max(1));

            let still_pending = self.pending_active.load(Ordering::Acquire);
            let seq_after = self.position_seq.load(Ordering::Acquire);
            if still_pending || seq_before != seq_after {
                continue;
            }

            let raw_pos = offset.saturating_add(played_frames.saturating_mul(1_000) / sr);
            let clamped = if duration > 0 {
                raw_pos.min(duration)
            } else {
                raw_pos
            };
            return (clamped, seq_before);
        }
    }
}

#[derive(Clone)]
pub struct AudioEngineHandle {
    cmd_tx: Sender<EngineCommand>,
    rt_shared: Arc<AudioRtShared>,
    timing: Arc<SharedTiming>,
    pipeline_info: Arc<RwLock<AudioPipelineInfo>>,
    /// 仅由控制面持有（实时音频回调绝不触碰），用于新指令到达瞬间同步打断阻塞中的渐进式读取
    active_progressive: Arc<Mutex<Option<Arc<ProgressiveCacheHandle>>>>,
}

impl AudioEngineHandle {
    pub fn start(app: AppHandle, initial_volume: f32) -> Self {
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded::<EngineCommand>();
        let (spec_rx_tx, spec_rx_rx) = crossbeam_channel::unbounded::<HeapCons<f32>>();

        let rt_shared = Arc::new(AudioRtShared::new(initial_volume));
        let timing = Arc::new(SharedTiming::new());
        let pipeline_info = Arc::new(RwLock::new(AudioPipelineInfo::default()));
        let active_progressive = Arc::new(Mutex::new(None));

        let decoder_app = app.clone();
        let decoder_rt = rt_shared.clone();
        let decoder_timing = timing.clone();
        let decoder_info = pipeline_info.clone();

        std::thread::Builder::new()
            .name("audio-decoder-engine".into())
            .spawn(move || {
                run_decoder_engine_loop(
                    decoder_app,
                    cmd_rx,
                    spec_rx_tx,
                    decoder_rt,
                    decoder_timing,
                    decoder_info,
                );
            })
            .expect("failed to spawn audio decoder engine thread");

        let telemetry_app = app;
        let telemetry_rt = rt_shared.clone();
        let telemetry_timing = timing.clone();

        std::thread::Builder::new()
            .name("audio-telemetry-fft".into())
            .spawn(move || {
                run_telemetry_fft_loop(telemetry_app, spec_rx_rx, telemetry_rt, telemetry_timing);
            })
            .expect("failed to spawn audio telemetry fft thread");

        Self {
            cmd_tx,
            rt_shared,
            timing,
            pipeline_info,
            active_progressive,
        }
    }

    fn cancel_active_progressive(&self) {
        if let Ok(mut guard) = self.active_progressive.lock() {
            if let Some(prev) = guard.take() {
                prev.mark_cancelled();
            }
        }
    }

    fn bump_active_progressive_seek_gen(&self) -> u64 {
        if let Ok(guard) = self.active_progressive.lock() {
            if let Some(curr) = guard.as_ref() {
                return curr.bump_seek_generation();
            }
        }
        0
    }

    pub fn load_and_play(
        &self,
        source: AudioSource,
        track_id: String,
        start_playing: bool,
        official_loudness: Option<(f32, f32)>,
        fade_out_previous: bool,
    ) -> u64 {
        // 第一时间同步取消旧的渐进式音频源并唤醒 Condvar，彻底打断可能阻塞在 probe/read 的旧任务
        self.cancel_active_progressive();
        if let AudioSource::ProgressiveCache(ref handle) = source {
            if let Ok(mut guard) = self.active_progressive.lock() {
                *guard = Some(handle.clone());
            }
        }

        // 切歌指令发出瞬间同步递增 seq 并预置进度为 0，杜绝闪现上一首旧进度
        let seq = self.timing.begin_pending(0);
        let _ = self.cmd_tx.send(EngineCommand::LoadAndPlay {
            source,
            track_id,
            start_playing,
            seq,
            official_loudness,
            fade_out_previous,
        });
        seq
    }

    pub fn play(&self) {
        let _ = self.cmd_tx.send(EngineCommand::Play);
    }

    pub fn pause(&self) {
        let _ = self.cmd_tx.send(EngineCommand::Pause);
    }

    pub fn seek(&self, position_ms: u64) -> u64 {
        // 严禁在 Seek 时置位 cancelled 误杀下载流：仅递增单调 seek_generation 唤醒旧等待
        let seek_gen = self.bump_active_progressive_seek_gen();
        // Seek 受理瞬间同步递增 seq 并挂起目标进度，阻断旧帧回推
        let seq = self.timing.begin_pending(position_ms);
        let _ = self.cmd_tx.send(EngineCommand::Seek {
            position_ms,
            seq,
            seek_gen,
        });
        seq
    }

    pub fn set_volume(&self, volume: f32) {
        // 原子音量即时生效（微斜坡在实时回调平滑过渡），无需等待解码循环
        self.rt_shared.set_volume(volume);
        let _ = self.cmd_tx.send(EngineCommand::SetVolume(volume));
    }

    pub fn set_output_config(&self, config: AudioOutputConfig) {
        let _ = self.cmd_tx.send(EngineCommand::SetOutputConfig(config));
    }

    pub fn set_loudness_config(&self, config: LoudnessNormConfig) {
        let clean = config.sanitized();
        if !clean.enabled {
            // 关闭瞬间立即原子旁路，确保下一回调帧即刻撤除限幅器并回落至 1.0
            self.rt_shared.set_loudness_norm(false, 1.0);
        }
        let _ = self.cmd_tx.send(EngineCommand::SetLoudnessConfig(clean));
    }

    pub fn set_track_fade_config(&self, config: TrackFadeConfig) {
        let clean = config.sanitized();
        if !clean.enabled {
            self.rt_shared.set_outro_fade_window(0, 0);
        }
        let _ = self.cmd_tx.send(EngineCommand::SetTrackFadeConfig(clean));
    }

    pub fn update_track_official_loudness(
        &self,
        track_id: String,
        integrated_lufs: f32,
        sample_peak: f32,
    ) {
        let _ = self.cmd_tx.send(EngineCommand::UpdateTrackOfficialLoudness {
            track_id,
            integrated_lufs,
            sample_peak,
        });
    }

    /// 供设置弹窗“重置音频引擎”兜底按钮调用：打断挂起等待并强制销毁重建音频输出流
    pub fn reset_engine(&self) {
        let _ = self.bump_active_progressive_seek_gen();
        let _ = self.cmd_tx.send(EngineCommand::ResetEngine);
    }

    /// 手动切歌/不喜欢时触发短促余弦渐弱，消除直接硬切带来的突兀截断感
    pub fn fade_out_for_switch(&self, fade_ms: u32) {
        self.rt_shared.request_pause(fade_ms.clamp(120, 300));
    }

    /// 读取当前曲目真实累计收听毫秒数（暂停不累加、Seek 拖动不虚增，适用于后台托盘行为追踪）
    pub fn live_listened_ms(&self) -> u64 {
        self.rt_shared.cumulative_listened_ms()
    }

    pub fn stop(&self) -> u64 {
        self.cancel_active_progressive();
        let seq = self.timing.begin_pending(0);
        let _ = self.cmd_tx.send(EngineCommand::Stop { seq });
        seq
    }

    pub fn shutdown(&self) {
        self.cancel_active_progressive();
        self.rt_shared.request_hard_stop();
        let _ = self.cmd_tx.send(EngineCommand::Shutdown);
    }

    pub fn pipeline_info(&self) -> AudioPipelineInfo {
        self.pipeline_info
            .read()
            .expect("AudioPipelineInfo RwLock poisoned")
            .clone()
    }

    pub fn list_devices(&self) -> Vec<AudioDeviceInfo> {
        enumerate_output_devices()
    }

    pub fn current_position_seq(&self) -> u64 {
        self.timing.position_seq.load(Ordering::Acquire)
    }

    /// 无锁一致读取 `(live_position_ms, position_seq)`
    pub fn live_position_with_seq(&self) -> (u64, u64) {
        self.timing.read_position_with_seq(&self.rt_shared)
    }

    /// 根据实时音频线程已输出帧数精确反推当前播放毫秒进度（挂起期间返回目标进度）
    pub fn live_position_ms(&self) -> u64 {
        self.live_position_with_seq().0
    }
}

struct ActiveOutput {
    _stream: OutputStreamHandle,
    pcm_prod: HeapProd<f32>,
    output_sample_rate: u32,
    is_exclusive: bool,
    device_name: String,
    mode_label: String,
    bit_depth: Option<u8>,
    fallback_reason: Option<String>,
}

struct EngineContext {
    app: AppHandle,
    rt_shared: Arc<AudioRtShared>,
    timing: Arc<SharedTiming>,
    pipeline_info: Arc<RwLock<AudioPipelineInfo>>,
    spec_rx_tx: Sender<HeapCons<f32>>,

    output_config: AudioOutputConfig,
    loudness_config: LoudnessNormConfig,
    track_fade_config: TrackFadeConfig,
    loudness_analyzer: Option<LoudnessAnalyzer>,
    /// 已知精确响度 `(integrated_lufs, sample_peak, source)`（优先级：official > cached > tag）
    known_loudness: Option<(f32, f32, String)>,
    live_gain_linear: f32,
    live_persisted: bool,
    current_norm_gain_db: Option<f32>,
    current_norm_source: String,
    last_norm_ui_refresh: Instant,
    last_reported_norm_db: Option<f32>,

    output: Option<ActiveOutput>,
    decoder: Option<ActiveDecoder>,
    resampler: Option<AdaptiveResampler>,
    current_source: Option<AudioSource>,
    current_track_id: Option<String>,
    active_playing: bool,
    decoder_exhausted: bool,
    eof_flushed: bool,

    decoded_scratch: Vec<f32>,
    resampled_scratch: Vec<f32>,
    pending_push: Vec<f32>,
    pending_offset: usize,
    last_watchdog_check: Instant,
    last_watchdog_rebuild: Option<Instant>,
}

impl EngineContext {
    fn is_output_unhealthy(&self) -> Option<&'static str> {
        let out = self.output.as_ref()?;
        if !self.rt_shared.output_alive.load(Ordering::Acquire) {
            return Some("invalidated");
        }
        if self.active_playing
            && out.pcm_prod.occupied_len() >= 2
            && self.rt_shared.heartbeat_age_ms() > WATCHDOG_HEARTBEAT_STALL_MS
        {
            return Some("stalled");
        }
        None
    }

    /// 音频输出流看门狗：检测到设备失活（拔插耳机/休眠唤醒）或回调 >1500ms 无心跳时自动透明重建输出流
    fn ensure_output_healthy(&mut self, context: &str, force: bool) {
        let Some(reason) = self.is_output_unhealthy() else {
            return;
        };
        if !force {
            if let Some(last) = self.last_watchdog_rebuild {
                if last.elapsed() < WATCHDOG_REBUILD_COOLDOWN {
                    return;
                }
            }
        }
        self.last_watchdog_rebuild = Some(Instant::now());
        eprintln!(
            "[audio/watchdog] output stream stalled/invalidated -> rebuilt (reason={reason}, ctx={context})"
        );
        self.force_reopen_output(true);
    }

    fn open_or_reopen_output(&mut self, source_sample_rate: u32) -> Result<(), String> {
        let need_reopen = match &self.output {
            None => true,
            Some(out) => {
                // 设备失活或独占模式下切换不同采样率的歌曲时，重建流以保持 Bit-Perfect 原生采样率
                !self.rt_shared.output_alive.load(Ordering::Acquire)
                    || (self.output_config.exclusive_mode
                        && out.is_exclusive
                        && out.output_sample_rate != source_sample_rate)
            }
        };

        if !need_reopen {
            return Ok(());
        }

        // 先停止并释放旧流，再打开新流（特别是独占设备需先释放排他句柄）
        self.output = None;

        let opened_result = self.try_open_stream_for_config(
            self.output_config.device_name.as_deref(),
            self.output_config.exclusive_mode,
            source_sample_rate,
        );

        let (opened, pcm_prod) = match opened_result {
            Ok(pair) => pair,
            Err(primary_err)
                if self.output_config.device_name.is_some() || self.output_config.exclusive_mode =>
            {
                // 指定设备拔出或独占设备失效时，自动回退至系统默认共享设备，杜绝彻底静音假死
                eprintln!(
                    "[audio/watchdog] preferred output open failed ({primary_err}), falling back to system default shared device"
                );
                let (mut fallback_opened, prod) =
                    self.try_open_stream_for_config(None, false, source_sample_rate)?;
                if fallback_opened.fallback_reason.is_none() {
                    fallback_opened.fallback_reason =
                        Some(format!("原输出设备暂不可用，已自动切换至系统默认设备（{primary_err}）"));
                }
                (fallback_opened, prod)
            }
            Err(err) => return Err(err),
        };

        self.output = Some(ActiveOutput {
            _stream: opened.stream,
            pcm_prod,
            output_sample_rate: opened.actual_sample_rate,
            is_exclusive: opened.is_exclusive,
            device_name: opened.actual_device_name,
            mode_label: opened.mode_label,
            bit_depth: opened.actual_bit_depth,
            fallback_reason: opened.fallback_reason,
        });

        Ok(())
    }

    fn try_open_stream_for_config(
        &self,
        preferred_device: Option<&str>,
        exclusive_mode: bool,
        source_sample_rate: u32,
    ) -> Result<(crate::audio::output::OpenedOutput, HeapProd<f32>), String> {
        let (probed_rate, _) =
            probe_output_target(preferred_device, exclusive_mode, source_sample_rate);

        // 约 0.75 秒立体声无锁环形缓冲，兼顾抗抖动与低内存占用
        let pcm_capacity = ((probed_rate as usize) * 2 * 3 / 4).max(32_768);
        let pcm_rb = HeapRb::<f32>::new(pcm_capacity);
        let (pcm_prod, pcm_cons) = pcm_rb.split();

        let spec_rb = HeapRb::<f32>::new(SPECTRUM_RB_CAPACITY);
        let (spec_prod, spec_cons) = spec_rb.split();

        let opened = open_output_stream(
            preferred_device,
            exclusive_mode,
            source_sample_rate,
            self.rt_shared.clone(),
            pcm_cons,
            spec_prod,
        )?;

        let _ = self.spec_rx_tx.send(spec_cons);
        Ok((opened, pcm_prod))
    }

    fn force_reopen_output(&mut self, clear_seek_interrupt: bool) {
        if clear_seek_interrupt {
            self.sync_current_progressive_seek_gen(None);
        }
        let source_rate = self
            .decoder
            .as_ref()
            .map(|d| d.stream_info().source_sample_rate)
            .unwrap_or(48_000);

        // 先记住当前真实进度，切换设备/重建后无缝从原位置继续
        let resume_ms = if self.decoder.is_some() {
            Some(self.timing.read_position_with_seq(&self.rt_shared).0)
        } else {
            None
        };

        let reopen_seq = resume_ms.map(|pos| self.timing.begin_pending(pos));

        let was_playing = self.active_playing;
        self.rt_shared.request_hard_stop();
        self.output = None;

        if let Err(err) = self.open_or_reopen_output(source_rate) {
            if let (Some(seq), Some(pos)) = (reopen_seq, resume_ms) {
                self.timing.finish_pending(seq, pos);
            }
            self.record_error(err);
            return;
        }

        if let (Some(dec), Some(out)) = (&mut self.decoder, &self.output) {
            let info = dec.stream_info();
            match AdaptiveResampler::new(info.source_sample_rate, out.output_sample_rate) {
                Ok(res) => self.resampler = Some(res),
                Err(err) => {
                    if let (Some(seq), Some(pos)) = (reopen_seq, resume_ms) {
                        self.timing.finish_pending(seq, pos);
                    }
                    self.record_error(err);
                    return;
                }
            }
            let actual_ms = if let Some(pos) = resume_ms {
                dec.seek(pos).unwrap_or(pos)
            } else {
                0
            };
            self.pending_push.clear();
            self.pending_offset = 0;
            self.decoder_exhausted = false;
            self.eof_flushed = false;
            self.rt_shared.reset_playback_counters();
            self.rt_shared.set_seek_offset_ms(actual_ms);
            self.rt_shared.set_lead_in_ms(TRACK_LEAD_IN_SILENCE_MS);
            if was_playing {
                self.rt_shared.request_play(FADE_IN_SEEK_MS);
            } else {
                self.rt_shared.request_hard_stop();
            }
            self.rt_shared.bump_generation();
            if let Some(seq) = reopen_seq {
                self.timing.finish_pending(seq, actual_ms);
            }
        }

        self.update_outro_fade_window();
        self.refresh_pipeline_info(None);
    }

    fn update_outro_fade_window(&self) {
        let fade_ms = u64::from(self.track_fade_config.outro_fade_ms());
        let duration_ms = self.timing.duration_ms.load(Ordering::Acquire);
        if fade_ms > 0 && duration_ms > fade_ms.saturating_add(3_000) {
            self.rt_shared
                .set_outro_fade_window(duration_ms.saturating_sub(fade_ms), duration_ms);
        } else {
            self.rt_shared.set_outro_fade_window(0, 0);
        }
    }

    fn sync_current_progressive_seek_gen(&self, seek_gen: Option<u64>) {
        if let Some(AudioSource::ProgressiveCache(ref handle)) = self.current_source {
            match seek_gen {
                Some(g) => handle.sync_active_seek_generation(g),
                None => handle.sync_active_seek_to_latest(),
            }
        }
    }

    fn emit_immediate_tick(&self, position_ms: u64, seq: u64) {
        let state = self.app.state::<AppState>();
        let duration_ms = self.timing.duration_ms.load(Ordering::Acquire);
        let track_id = self.current_track_id.clone().or_else(|| state.current_track_id());
        state.sync_live_position(position_ms);
        state.emit_playback_tick_payload(
            &self.app,
            &PlaybackTickPayload {
                track_id,
                position_ms,
                duration_ms,
                is_playing: self.active_playing,
                seq,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_load_and_play(
        &mut self,
        source: AudioSource,
        track_id: String,
        start_playing: bool,
        seq: u64,
        official_loudness: Option<(f32, f32)>,
        fade_out_previous: bool,
        cmd_rx: &Receiver<EngineCommand>,
    ) {
        // 手动切歌时对旧曲执行短促余弦渐弱（180~240ms）；若旧曲已自然播完 EOF 排空则跳过重复等待
        if fade_out_previous
            && self.track_fade_config.enabled
            && self.active_playing
            && !self.eof_flushed
            && self.output.is_some()
        {
            let fade_ms = self.track_fade_config.switch_fade_out_ms();
            if fade_ms > 0 {
                if !self.rt_shared.is_fading_out.load(Ordering::Acquire) {
                    self.rt_shared.request_pause(fade_ms);
                }
                let deadline = Instant::now() + Duration::from_millis(u64::from(fade_ms) + 25);
                while self.rt_shared.is_fading_out.load(Ordering::Acquire)
                    && Instant::now() < deadline
                    && cmd_rx.is_empty()
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }

        self.rt_shared.request_hard_stop();
        self.rt_shared.set_outro_fade_window(0, 0);
        self.rt_shared.set_seek_offset_ms(0);
        self.pending_push.clear();
        self.pending_offset = 0;
        self.decoder_exhausted = false;
        self.eof_flushed = false;
        self.rt_shared.reset_playback_counters();
        self.rt_shared.reset_cumulative_listened();
        self.rt_shared.bump_generation();

        // 若旧输出流已失效或卡死，在载入新曲前主动重建
        if self.is_output_unhealthy().is_some() {
            eprintln!("[audio/watchdog] output stream stalled/invalidated -> rebuilt (ctx=load)");
            self.output = None;
        }

        // 若该渐进式源在入队后已被更新的切歌指令取消，直接安全跳过不阻塞
        if let AudioSource::ProgressiveCache(ref h) = source {
            if h.cancelled.load(Ordering::Acquire) {
                self.timing.finish_pending(seq, 0);
                return;
            }
            h.sync_active_seek_to_latest();
        }

        let (decoder, info) = match ActiveDecoder::open(&source) {
            Ok(ok) => ok,
            Err(err) => {
                let was_cancelled = matches!(
                    &source,
                    AudioSource::ProgressiveCache(h) if h.cancelled.load(Ordering::Acquire)
                );
                self.decoder = None;
                self.resampler = None;
                self.current_source = None;
                self.active_playing = false;
                self.timing.finish_pending(seq, 0);
                if !was_cancelled {
                    self.record_error(err);
                }
                return;
            }
        };

        if let Err(err) = self.open_or_reopen_output(info.source_sample_rate) {
            self.decoder = None;
            self.resampler = None;
            self.current_source = None;
            self.active_playing = false;
            self.timing.finish_pending(seq, 0);
            self.record_error(err);
            return;
        }

        let output_rate = self
            .output
            .as_ref()
            .map(|o| o.output_sample_rate)
            .unwrap_or(48_000);

        let resampler = match AdaptiveResampler::new(info.source_sample_rate, output_rate) {
            Ok(r) => r,
            Err(err) => {
                self.decoder = None;
                self.resampler = None;
                self.current_source = None;
                self.active_playing = false;
                self.timing.finish_pending(seq, 0);
                self.record_error(err);
                return;
            }
        };

        self.timing
            .duration_ms
            .store(info.duration_ms, Ordering::Release);
        self.timing.finish_pending(seq, 0);

        // 若解码器得知更精确的曲目时长（例如部分无 tag 的 WAV/FLAC），同步回 AppState
        if info.duration_ms > 0 {
            let state = self.app.state::<AppState>();
            state.update_track_duration_if_missing(&track_id, info.duration_ms, &self.app);
        }

        // 响度来源严格优先级：
        // 1) QQ 音乐官方 `volume.gain/peak`（00:00 即刻精准，同步写入 SQLite 供离线缓存复听复用）
        // 2) SQLite 已缓存响度（`official` / `cached` / 本地 ReplayGain `tag`）
        // 3) 首次播放且无元数据的曲目 -> 开启响度均衡时启动实时 EBU R128 K 加权分析器
        let resolved_known = if let Some((lufs, peak)) = official_loudness {
            if let Some(db) = self.app.try_state::<StorageDb>() {
                let _ = db.upsert_track_loudness(&track_id, lufs, peak, "official");
            }
            Some((lufs, peak, "official".to_string()))
        } else {
            self.app
                .try_state::<StorageDb>()
                .and_then(|db| db.get_track_loudness(&track_id).ok().flatten())
                .map(|rec| (rec.integrated_lufs, rec.sample_peak, rec.source))
        };

        self.known_loudness = resolved_known;
        self.live_gain_linear = 1.0;
        self.live_persisted = self.known_loudness.is_some();
        self.last_reported_norm_db = None;
        self.last_norm_ui_refresh = Instant::now();
        self.loudness_analyzer = if self.known_loudness.is_none() && self.loudness_config.enabled {
            Some(LoudnessAnalyzer::new(info.source_sample_rate))
        } else {
            None
        };

        self.decoder = Some(decoder);
        self.resampler = Some(resampler);
        self.current_source = Some(source);
        self.current_track_id = Some(track_id);
        self.apply_loudness_for_current_state(false);
        self.update_outro_fade_window();
        self.rt_shared.set_seek_offset_ms(0);
        // 新曲起播前预置 ~120ms 静音前导帧，避免 DAC/蓝牙唤醒吞掉歌曲第一个鼓点或第一个字
        self.rt_shared.set_lead_in_ms(TRACK_LEAD_IN_SILENCE_MS);
        self.active_playing = start_playing;
        if start_playing {
            self.rt_shared
                .request_play(self.track_fade_config.intro_fade_ms());
        } else {
            self.rt_shared.request_hard_stop();
        }
        // 在应用新曲目响度增益与静音前导后刷新 generation，令实时回调在包络为 0 时直接锁定新曲目初始增益
        self.rt_shared.bump_generation();

        self.refresh_pipeline_info(None);
    }

    /// 响度配置实时热切换或切歌时重算并下发原子增益（无需重启当前播放）
    fn apply_loudness_for_current_state(&mut self, snap_live_gain: bool) {
        if !self.loudness_config.enabled {
            self.rt_shared.set_loudness_norm(false, 1.0);
            self.current_norm_gain_db = None;
            self.current_norm_source = "off".to_string();
            self.last_reported_norm_db = None;
            return;
        }

        if let Some((lufs, peak, ref src)) = self.known_loudness {
            let gain =
                compute_norm_linear_gain(lufs, peak, self.loudness_config.target_lufs, false);
            let db = linear_to_db(gain);
            self.rt_shared.set_loudness_norm(true, gain);
            self.current_norm_gain_db = Some(db);
            self.current_norm_source = src.clone();
            self.last_reported_norm_db = Some(db);
            return;
        }

        // 若用户在播歌中途才首次开启响度均衡，且当前曲目尚无缓存记录，则即时惰性创建分析器
        if self.loudness_analyzer.is_none() {
            if let Some(ref dec) = self.decoder {
                let sr = dec.stream_info().source_sample_rate;
                self.loudness_analyzer = Some(LoudnessAnalyzer::new(sr));
                self.live_gain_linear = 1.0;
                self.live_persisted = false;
            }
        }

        if let Some(ref analyzer) = self.loudness_analyzer {
            if let Some(live_lufs) = analyzer.live_active_lufs() {
                let target_gain = compute_norm_linear_gain(
                    live_lufs,
                    analyzer.sample_peak(),
                    self.loudness_config.target_lufs,
                    true,
                );
                if snap_live_gain {
                    self.live_gain_linear = target_gain;
                }
                let db = linear_to_db(self.live_gain_linear);
                self.rt_shared.set_loudness_norm(true, self.live_gain_linear);
                self.current_norm_gain_db = Some(db);
                self.current_norm_source = "live".to_string();
                self.last_reported_norm_db = Some(db);
            } else {
                self.live_gain_linear = 1.0;
                self.rt_shared.set_loudness_norm(true, 1.0);
                self.current_norm_gain_db = None;
                self.current_norm_source = "live".to_string();
                self.last_reported_norm_db = None;
            }
        } else {
            self.rt_shared.set_loudness_norm(true, 1.0);
            self.current_norm_gain_db = None;
            self.current_norm_source = "off".to_string();
            self.last_reported_norm_db = None;
        }
    }

    fn persist_live_loudness_if_ready(&mut self, force_eof: bool) {
        if self.live_persisted {
            return;
        }
        let Some(ref analyzer) = self.loudness_analyzer else {
            return;
        };
        if !force_eof && analyzer.active_seconds() < 25.0 {
            return;
        }
        let Some(lufs) = analyzer.integrated_lufs() else {
            return;
        };
        let peak = analyzer.sample_peak();
        let Some(track_id) = self.current_track_id.clone() else {
            return;
        };
        if let Some(db) = self.app.try_state::<StorageDb>() {
            if let Err(err) = db.upsert_track_loudness(&track_id, lufs, peak, "cached") {
                eprintln!("[audio/loudness] persist track_loudness failed: {err}");
            } else {
                self.live_persisted = true;
                self.known_loudness = Some((lufs, peak, "cached".to_string()));
            }
        }
    }

    fn handle_seek(&mut self, target_ms: u64, seq: u64, seek_gen: u64) {
        self.sync_current_progressive_seek_gen(Some(seek_gen));

        if self.decoder.is_none() {
            self.timing.finish_pending(seq, target_ms);
            self.emit_immediate_tick(target_ms, seq);
            return;
        }

        if self.active_playing {
            self.ensure_output_healthy("seek", true);
        }

        let fallback_ms = {
            let offset = self.timing.seek_offset_ms.load(Ordering::Acquire);
            let played = self.rt_shared.played_frames.load(Ordering::Relaxed);
            let sr = u64::from(self.rt_shared.sample_rate.load(Ordering::Acquire).max(1));
            offset.saturating_add(played.saturating_mul(1_000) / sr)
        };

        let Some(decoder) = &mut self.decoder else {
            self.timing.finish_pending(seq, target_ms);
            self.emit_immediate_tick(target_ms, seq);
            return;
        };

        // 无论之前是否已经到达 EOF，Seek 都要先清空所有残留解码/重采样暂存
        self.decoded_scratch.clear();
        self.resampled_scratch.clear();
        self.pending_push.clear();
        self.pending_offset = 0;
        self.decoder_exhausted = false;
        self.eof_flushed = false;

        match decoder.seek(target_ms) {
            Ok(actual_ms) => {
                if let Some(resampler) = &mut self.resampler {
                    resampler.reset();
                }
                if let Some(analyzer) = &mut self.loudness_analyzer {
                    analyzer.reset_transient_state();
                }
                // 严格原子顺序：
                // 1) 先清 decoder_eof / playback_finished / played_frames 并同步新偏移（Seek 无需 120ms 静音预热）；
                // 2) 再显式设置门控目标（Playing -> 50ms 短促渐强，Paused -> 硬静音，绝不卡在 FadingOut）；
                // 3) 最后递增 generation，让音频回调无论处于播放/渐弱/暂停态都无条件清空 ringbuf。
                self.rt_shared.reset_playback_counters();
                self.rt_shared.set_seek_offset_ms(actual_ms);
                self.rt_shared.set_lead_in_ms(0);
                if self.active_playing {
                    self.rt_shared.request_play(FADE_IN_SEEK_MS);
                } else {
                    self.rt_shared.request_hard_stop();
                }
                self.rt_shared.bump_generation();

                self.timing.finish_pending(seq, actual_ms);
                self.emit_immediate_tick(actual_ms, seq);
            }
            Err(err) => {
                let superseded = err.contains(SEEK_INTERRUPTED_MARKER)
                    || matches!(
                        &self.current_source,
                        Some(AudioSource::ProgressiveCache(h)) if h.has_newer_seek()
                    );
                if superseded {
                    // 已有更新的 Seek 在队列等待：不报错、不清除新 Seek 的挂起状态，立即让主循环处理最新目标
                    self.timing.finish_pending(seq, target_ms);
                    return;
                }

                eprintln!("[audio/seek] seek(target={target_ms}ms, seq={seq}) failed: {err}");
                // 失败安全恢复：复位解码器与重采样器状态，绝不退出线程、绝不让 eof_flushed/FadingOut 卡死
                decoder.reset_state();
                if let Some(resampler) = &mut self.resampler {
                    resampler.reset();
                }
                self.eof_flushed = false;
                self.rt_shared.decoder_eof.store(false, Ordering::Release);
                self.rt_shared
                    .playback_finished
                    .store(false, Ordering::Release);
                if self.active_playing {
                    self.rt_shared.request_play(FADE_IN_SEEK_MS);
                } else {
                    self.rt_shared.request_hard_stop();
                }
                self.timing.finish_pending(seq, fallback_ms);
                self.emit_immediate_tick(fallback_ms, seq);
            }
        }
    }

    fn handle_stop(&mut self, seq: u64) {
        self.active_playing = false;
        self.rt_shared.request_hard_stop();
        self.rt_shared.set_outro_fade_window(0, 0);
        self.rt_shared.set_seek_offset_ms(0);
        self.rt_shared.reset_playback_counters();
        self.rt_shared.reset_cumulative_listened();
        self.rt_shared.bump_generation();
        self.timing.finish_pending(seq, 0);
        self.pending_push.clear();
        self.pending_offset = 0;
        self.decoder_exhausted = false;
        self.eof_flushed = false;
        self.decoder = None;
        self.resampler = None;
        self.current_source = None;
        self.current_track_id = None;
        self.loudness_analyzer = None;
        self.known_loudness = None;
        self.live_gain_linear = 1.0;
        self.live_persisted = false;
        self.current_norm_gain_db = None;
        self.current_norm_source = "off".to_string();
        self.last_reported_norm_db = None;
        self.rt_shared
            .set_loudness_norm(self.loudness_config.enabled, 1.0);
        self.refresh_pipeline_info(None);
    }

    /// 推入尽可能多的已解码/重采样 PCM 到无锁环形缓冲；返回 true 表示缓冲仍有空间可继续解码
    fn pump_audio_chunk(&mut self) -> bool {
        let Some(output) = &mut self.output else {
            return false;
        };

        // 先把上次未完全塞入环形队列的残留样本推完（包含重采样 EOF 尾帧）
        if self.pending_offset < self.pending_push.len() {
            let written = output
                .pcm_prod
                .push_slice(&self.pending_push[self.pending_offset..]);
            self.pending_offset += written;
            if self.pending_offset < self.pending_push.len() {
                return false;
            }
            self.pending_push.clear();
            self.pending_offset = 0;
            // 若解码器已到 EOF 且所有重采样尾帧已彻底进入 ringbuf，此刻才通知实时回调准备排空切歌
            if self.decoder_exhausted && !self.eof_flushed {
                self.eof_flushed = true;
                self.rt_shared.decoder_eof.store(true, Ordering::Release);
                return false;
            }
        }

        if self.eof_flushed || self.decoder_exhausted {
            return false;
        }

        // 环形缓冲剩余空间不足一个解码块时短暂让出 CPU，避免忙等
        if output.pcm_prod.vacant_len() < 4096 {
            return false;
        }

        let (Some(decoder), Some(resampler)) = (&mut self.decoder, &mut self.resampler) else {
            return false;
        };

        match decoder.next_stereo_chunk(&mut self.decoded_scratch) {
            Ok(true) => {
                let mut live_ui_dirty = false;
                if self.loudness_config.enabled {
                    if let Some(analyzer) = &mut self.loudness_analyzer {
                        let steps = analyzer.push_interleaved(&self.decoded_scratch);
                        if steps > 0 {
                            if let Some(live_lufs) = analyzer.live_active_lufs() {
                                let target_gain = compute_norm_linear_gain(
                                    live_lufs,
                                    analyzer.sample_peak(),
                                    self.loudness_config.target_lufs,
                                    true,
                                );
                                // 极缓平滑收敛（每 100ms 步进 alpha=0.08，~1.2s 时间常数，彻底消除抽吸感）
                                for _ in 0..steps.min(10) {
                                    self.live_gain_linear +=
                                        0.08 * (target_gain - self.live_gain_linear);
                                }
                                self.rt_shared
                                    .set_loudness_norm(true, self.live_gain_linear);
                                let db = linear_to_db(self.live_gain_linear);
                                self.current_norm_gain_db = Some(db);
                                self.current_norm_source = "live".to_string();
                                if self.last_norm_ui_refresh.elapsed() >= Duration::from_secs(1)
                                    && self
                                        .last_reported_norm_db
                                        .is_none_or(|prev| (prev - db).abs() >= 0.2)
                                {
                                    self.last_norm_ui_refresh = Instant::now();
                                    self.last_reported_norm_db = Some(db);
                                    live_ui_dirty = true;
                                }
                            }
                        }
                    }
                }

                if let Err(err) =
                    resampler.process_interleaved(&self.decoded_scratch, &mut self.resampled_scratch)
                {
                    self.record_error(err);
                    self.active_playing = false;
                    self.rt_shared.request_hard_stop();
                    return false;
                }
                let mut pushed_all = true;
                if !self.resampled_scratch.is_empty() {
                    let written = output.pcm_prod.push_slice(&self.resampled_scratch);
                    if written < self.resampled_scratch.len() {
                        self.pending_push
                            .extend_from_slice(&self.resampled_scratch[written..]);
                        self.pending_offset = 0;
                        pushed_all = false;
                    }
                }
                // 在释放 output/decoder/resampler 借用后执行可选持久化与低频 UI 刷新
                let _ = (decoder, resampler, output);
                if self.loudness_config.enabled && !self.live_persisted {
                    self.persist_live_loudness_if_ready(false);
                }
                if live_ui_dirty {
                    self.refresh_pipeline_info(None);
                }
                pushed_all
            }
            Ok(false) => {
                // 若是因为新切歌取消旧渐进式源引起的提早 EOF，绝不误标 playback_finished 导致连跳
                let cancelled = matches!(
                    &self.current_source,
                    Some(AudioSource::ProgressiveCache(handle))
                        if handle.cancelled.load(Ordering::Acquire)
                );
                if cancelled {
                    return false;
                }
                // 解码 EOF：先冲刷全部重采样器尾帧到 ringbuf / pending_push，
                // 严禁在 pending_push 还有未入队尾帧时提前置位 decoder_eof
                if resampler.flush_eof(&mut self.resampled_scratch).is_ok()
                    && !self.resampled_scratch.is_empty()
                {
                    let written = output.pcm_prod.push_slice(&self.resampled_scratch);
                    if written < self.resampled_scratch.len() {
                        self.pending_push
                            .extend_from_slice(&self.resampled_scratch[written..]);
                        self.pending_offset = 0;
                    }
                }
                let _ = (decoder, resampler, output);
                if self.loudness_config.enabled && !self.live_persisted {
                    self.persist_live_loudness_if_ready(true);
                }
                self.decoder_exhausted = true;
                if self.pending_offset >= self.pending_push.len() {
                    self.eof_flushed = true;
                    self.rt_shared.decoder_eof.store(true, Ordering::Release);
                }
                false
            }
            Err(err) => {
                let seek_interrupted = matches!(
                    &self.current_source,
                    Some(AudioSource::ProgressiveCache(handle)) if handle.has_newer_seek()
                );
                let cancelled = matches!(
                    &self.current_source,
                    Some(AudioSource::ProgressiveCache(handle))
                        if handle.cancelled.load(Ordering::Acquire)
                );
                // Seek 主动打断了阻塞中的流读取：不报错、不标 EOF，立即让主循环处理排队的 Seek 命令
                if err.contains(SEEK_INTERRUPTED_MARKER) || seek_interrupted {
                    return false;
                }
                if cancelled {
                    return false;
                }
                eprintln!("[audio/seek] decode chunk error: {err}");
                self.record_error(err);
                self.eof_flushed = true;
                self.rt_shared.decoder_eof.store(true, Ordering::Release);
                false
            }
        }
    }

    fn refresh_pipeline_info(&self, last_error: Option<String>) {
        let dec_info = self.decoder.as_ref().map(|d| d.stream_info());
        let resampled = self.resampler.as_ref().is_some_and(|r| r.is_active());

        let mut guard = self
            .pipeline_info
            .write()
            .expect("AudioPipelineInfo RwLock poisoned");

        guard.requested_device = self.output_config.device_name.clone();
        guard.exclusive_requested = self.output_config.exclusive_mode;
        guard.resampled = resampled;
        guard.last_error = last_error;
        guard.loudness_norm_enabled = self.loudness_config.enabled;
        guard.loudness_target_lufs = self.loudness_config.target_lufs;
        guard.norm_gain_db = self.current_norm_gain_db;
        guard.norm_source = self.current_norm_source.clone();

        if let Some(out) = &self.output {
            guard.active_device = out.device_name.clone();
            guard.is_exclusive_active = out.is_exclusive;
            guard.mode_label = out.mode_label.clone();
            guard.output_sample_rate = out.output_sample_rate;
            guard.fallback_reason = out.fallback_reason.clone();
            guard.bit_depth = dec_info
                .as_ref()
                .and_then(|d| d.bit_depth)
                .or(out.bit_depth);
        }

        if let Some(info) = dec_info {
            guard.source_sample_rate = info.source_sample_rate;
            guard.format_label = info.format_label;
        } else {
            guard.source_sample_rate = 0;
            guard.format_label = "待机".to_string();
        }
        drop(guard);

        let state = self.app.state::<AppState>();
        state.emit_state_changed(&self.app);
    }

    fn record_error(&self, err: String) {
        eprintln!("[audio/engine] {err}");
        self.refresh_pipeline_info(Some(err));
    }
}

/// 合并通道中积压的连续 `Seek` 命令：跳过中间过期目标，仅执行最后一个目标位置；
/// 中间夹杂的 `SetVolume` 直接实时应用，遇到其他控制命令则原样保序返回供下一轮立即执行。
fn coalesce_queued_seeks(
    mut position_ms: u64,
    mut seq: u64,
    mut seek_gen: u64,
    cmd_rx: &Receiver<EngineCommand>,
    rt_shared: &AudioRtShared,
) -> (u64, u64, u64, Option<EngineCommand>) {
    loop {
        match cmd_rx.try_recv() {
            Ok(EngineCommand::Seek {
                position_ms: next_pos,
                seq: next_seq,
                seek_gen: next_gen,
            }) => {
                position_ms = next_pos;
                seq = next_seq;
                seek_gen = next_gen;
            }
            Ok(EngineCommand::SetVolume(vol)) => {
                rt_shared.set_volume(vol);
            }
            Ok(other) => return (position_ms, seq, seek_gen, Some(other)),
            Err(_) => return (position_ms, seq, seek_gen, None),
        }
    }
}

fn run_decoder_engine_loop(
    app: AppHandle,
    cmd_rx: Receiver<EngineCommand>,
    spec_rx_tx: Sender<HeapCons<f32>>,
    rt_shared: Arc<AudioRtShared>,
    timing: Arc<SharedTiming>,
    pipeline_info: Arc<RwLock<AudioPipelineInfo>>,
) {
    let mut ctx = EngineContext {
        app,
        rt_shared,
        timing,
        pipeline_info,
        spec_rx_tx,
        output_config: AudioOutputConfig::default(),
        loudness_config: LoudnessNormConfig::default(),
        track_fade_config: TrackFadeConfig::default(),
        loudness_analyzer: None,
        known_loudness: None,
        live_gain_linear: 1.0,
        live_persisted: false,
        current_norm_gain_db: None,
        current_norm_source: "off".to_string(),
        last_norm_ui_refresh: Instant::now(),
        last_reported_norm_db: None,
        output: None,
        decoder: None,
        resampler: None,
        current_source: None,
        current_track_id: None,
        active_playing: false,
        decoder_exhausted: false,
        eof_flushed: false,
        decoded_scratch: Vec::with_capacity(8192),
        resampled_scratch: Vec::with_capacity(8192),
        pending_push: Vec::with_capacity(8192),
        pending_offset: 0,
        last_watchdog_check: Instant::now(),
        last_watchdog_rebuild: None,
    };

    let mut queued_cmd: Option<EngineCommand> = None;

    loop {
        if ctx.active_playing && ctx.last_watchdog_check.elapsed() >= WATCHDOG_CHECK_INTERVAL {
            ctx.last_watchdog_check = Instant::now();
            ctx.ensure_output_healthy("loop", false);
        }

        // 处于播放中且仍需填充解码数据：非阻塞拉取命令并持续解码；
        // 处于播放中但已冲刷 EOF 等待尾帧排空：100ms 定时唤醒以保证看门狗存活；
        // 真正暂停/空闲时：阻塞在命令通道上，零 CPU 占用。
        let should_decode = ctx.active_playing
            && ctx.decoder.is_some()
            && (!ctx.eof_flushed || ctx.pending_offset < ctx.pending_push.len());

        let cmd = if let Some(pending) = queued_cmd.take() {
            Some(pending)
        } else if should_decode {
            match cmd_rx.try_recv() {
                Ok(c) => Some(c),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => break,
            }
        } else if ctx.active_playing {
            match cmd_rx.recv_timeout(Duration::from_millis(100)) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match cmd_rx.recv() {
                Ok(c) => Some(c),
                Err(_) => break,
            }
        };

        if let Some(command) = cmd {
            match command {
                EngineCommand::LoadAndPlay {
                    source,
                    track_id,
                    start_playing,
                    seq,
                    official_loudness,
                    fade_out_previous,
                } => ctx.handle_load_and_play(
                    source,
                    track_id,
                    start_playing,
                    seq,
                    official_loudness,
                    fade_out_previous,
                    &cmd_rx,
                ),
                EngineCommand::Play => {
                    ctx.ensure_output_healthy("play", true);
                    if ctx.decoder.is_some() {
                        ctx.active_playing = true;
                        ctx.rt_shared.request_play(FADE_IN_PLAY_MS);
                    }
                }
                EngineCommand::Pause => {
                    ctx.active_playing = false;
                    ctx.rt_shared.request_pause(FADE_OUT_PAUSE_MS);
                }
                EngineCommand::Seek {
                    position_ms,
                    seq,
                    seek_gen,
                } => {
                    let (final_pos, final_seq, final_gen, next_cmd) =
                        coalesce_queued_seeks(position_ms, seq, seek_gen, &cmd_rx, &ctx.rt_shared);
                    queued_cmd = next_cmd;
                    ctx.handle_seek(final_pos, final_seq, final_gen);
                }
                EngineCommand::SetVolume(vol) => ctx.rt_shared.set_volume(vol),
                EngineCommand::SetOutputConfig(cfg) => {
                    ctx.output_config = cfg;
                    ctx.force_reopen_output(false);
                }
                EngineCommand::SetLoudnessConfig(cfg) => {
                    ctx.loudness_config = cfg.sanitized();
                    ctx.apply_loudness_for_current_state(true);
                    ctx.refresh_pipeline_info(None);
                }
                EngineCommand::SetTrackFadeConfig(cfg) => {
                    ctx.track_fade_config = cfg.sanitized();
                    ctx.update_outro_fade_window();
                }
                EngineCommand::UpdateTrackOfficialLoudness {
                    track_id,
                    integrated_lufs,
                    sample_peak,
                } => {
                    if ctx.current_track_id.as_deref() == Some(track_id.as_str()) {
                        ctx.known_loudness =
                            Some((integrated_lufs, sample_peak, "official".to_string()));
                        ctx.loudness_analyzer = None;
                        ctx.live_persisted = true;
                        ctx.apply_loudness_for_current_state(true);
                        ctx.refresh_pipeline_info(None);
                    }
                }
                EngineCommand::ResetEngine => {
                    eprintln!("[audio/watchdog] manual audio engine reset requested -> rebuilt");
                    ctx.last_watchdog_rebuild = Some(Instant::now());
                    ctx.force_reopen_output(true);
                }
                EngineCommand::Stop { seq } => ctx.handle_stop(seq),
                EngineCommand::Shutdown => break,
            }
            continue;
        }

        // 持续解码填充无锁环形队列；若缓冲已满则以 5ms 超时等待 cmd_rx，
        // 只要有新 Seek/Play/Pause/LoadAndPlay 到达立刻微秒级唤醒，绝不阻塞死等
        if !ctx.pump_audio_chunk() {
            match cmd_rx.recv_timeout(Duration::from_millis(5)) {
                Ok(c) => queued_cmd = Some(c),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }
}

/// 独立高频遥测与 `rustfft` 频谱线程（约 33 FPS，主窗口销毁至托盘时自动跳过 FFT 与 IPC）
fn run_telemetry_fft_loop(
    app: AppHandle,
    spec_rx_rx: Receiver<HeapCons<f32>>,
    rt_shared: Arc<AudioRtShared>,
    timing: Arc<SharedTiming>,
) {
    let mut spec_cons: Option<HeapCons<f32>> = None;
    let mut analyzer = SpectrumAnalyzer::new(48_000);
    let mut sample_drain = vec![0.0f32; 2048];
    let mut last_tick_emit = Instant::now();
    let mut last_smtc_sync = Instant::now();
    let mut spectrum_active_in_ui = false;

    loop {
        let state = app.state::<AppState>();
        if state.is_quitting() {
            break;
        }

        // 接收最新切换后的音频输出频谱通道
        while let Ok(new_cons) = spec_rx_rx.try_recv() {
            spec_cons = Some(new_cons);
            analyzer.clear();
        }

        // 1. 无论主窗口是否存活，始终检测 EOF 自动切歌（确保后台托盘续播无缝切换下一首）
        if rt_shared.playback_finished.swap(false, Ordering::AcqRel) {
            state.on_track_eof(&app);
        }

        // 低频校准 SMTC 时间轴进度（每 8 秒一次，无论主窗口是否销毁均保持系统媒体面板时间准确）
        let is_playing = rt_shared.is_playing.load(Ordering::Acquire);
        if is_playing && last_smtc_sync.elapsed() >= Duration::from_secs(8) {
            last_smtc_sync = Instant::now();
            let duration_ms = timing.duration_ms.load(Ordering::Acquire);
            let (position_ms, _) = timing.read_position_with_seq(&rt_shared);
            state.sync_live_position(position_ms);
            if let Some(mc) = app.try_state::<crate::media_controls::MediaControlsHandle>() {
                mc.update_timeline(position_ms, duration_ms);
            }
        }

        let window_alive = app.get_webview_window("main").is_some();
        if !window_alive {
            // 托盘省电关键优化：主窗口销毁期间彻底跳过 FFT 计算与事件广播
            if let Some(cons) = &mut spec_cons {
                cons.clear();
            }
            analyzer.clear();
            spectrum_active_in_ui = false;
            std::thread::sleep(Duration::from_millis(TRAY_POLL_INTERVAL_MS));
            continue;
        }

        let sample_rate = rt_shared.sample_rate.load(Ordering::Acquire).max(8_000);
        analyzer.set_sample_rate(sample_rate);

        if is_playing {
            // 2. 精确进度推送（每 ~80ms 一次；挂起态期间稳定推送目标进度与最新 seq，绝不回推旧值）
            if last_tick_emit.elapsed() >= Duration::from_millis(TICK_EMIT_INTERVAL_MS) {
                last_tick_emit = Instant::now();
                let duration_ms = timing.duration_ms.load(Ordering::Acquire);
                let (position_ms, seq) = timing.read_position_with_seq(&rt_shared);

                let track_id = state.current_track_id();
                state.sync_live_position(position_ms);
                state.emit_playback_tick_payload(
                    &app,
                    &PlaybackTickPayload {
                        track_id,
                        position_ms,
                        duration_ms,
                        is_playing: true,
                        seq,
                    },
                );
            }

            // 3. 消费音频回调非阻塞投递的样本并计算真实 Hann-FFT 频谱
            if let Some(cons) = &mut spec_cons {
                loop {
                    let count = cons.pop_slice(&mut sample_drain);
                    if count == 0 {
                        break;
                    }
                    analyzer.push_samples(&sample_drain[..count]);
                }
            }

            let bands = analyzer.compute_frame();
            spectrum_active_in_ui = true;
            state.emit_spectrum_frame(
                &app,
                &SpectrumFramePayload {
                    bands,
                    active: true,
                },
            );
        } else if spectrum_active_in_ui {
            // 暂停后平滑衰减归零，归零后即停止高频推送
            if let Some(cons) = &mut spec_cons {
                cons.clear();
            }
            let (bands, still_active) = analyzer.decay_idle();
            spectrum_active_in_ui = still_active;
            state.emit_spectrum_frame(
                &app,
                &SpectrumFramePayload {
                    bands: if still_active {
                        bands
                    } else {
                        vec![0.0; SPECTRUM_BANDS]
                    },
                    active: still_active,
                },
            );
        }

        std::thread::sleep(Duration::from_millis(TELEMETRY_INTERVAL_MS));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::output::RtRenderKernel;

    #[test]
    fn coalesces_burst_seeks_while_preserving_volume_and_following_command() {
        let (tx, rx) = crossbeam_channel::unbounded::<EngineCommand>();
        let rt_shared = AudioRtShared::new(0.5);

        let _ = tx.send(EngineCommand::Seek {
            position_ms: 10_000,
            seq: 2,
            seek_gen: 1,
        });
        let _ = tx.send(EngineCommand::SetVolume(0.85));
        let _ = tx.send(EngineCommand::Seek {
            position_ms: 25_000,
            seq: 3,
            seek_gen: 2,
        });
        let _ = tx.send(EngineCommand::Seek {
            position_ms: 42_000,
            seq: 4,
            seek_gen: 3,
        });
        let _ = tx.send(EngineCommand::Pause);

        let (pos, seq, gen, next_cmd) = coalesce_queued_seeks(5_000, 1, 0, &rx, &rt_shared);
        assert_eq!(pos, 42_000);
        assert_eq!(seq, 4);
        assert_eq!(gen, 3);
        assert!((rt_shared.volume() - 0.85).abs() < 0.001);
        assert!(matches!(next_cmd, Some(EngineCommand::Pause)));
    }

    #[test]
    fn high_frequency_seeks_paused_playing_and_near_eof_never_deadlock_and_resume_audio() {
        let rt_shared = Arc::new(AudioRtShared::new(0.9));
        let timing = Arc::new(SharedTiming::new());
        let out_rate = 48_000u32;
        rt_shared.mark_output_opened(out_rate);

        let (mut pcm_prod, pcm_cons) = HeapRb::<f32>::new(out_rate as usize * 2).split();
        let (spec_prod, _spec_cons) = HeapRb::<f32>::new(1024).split();
        let mut kernel = RtRenderKernel::new(rt_shared.clone(), pcm_cons, spec_prod, out_rate);

        let (mut decoder, info) = ActiveDecoder::open(&AudioSource::BuiltInTestTone {
            duration_secs: 30,
            sample_rate: 44_100,
        })
        .expect("open built-in tone");
        let mut resampler =
            AdaptiveResampler::new(info.source_sample_rate, out_rate).expect("resampler");
        timing.duration_ms.store(info.duration_ms, Ordering::Release);

        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded::<EngineCommand>();
        let stop_render = Arc::new(AtomicBool::new(false));
        let non_zero_samples = Arc::new(AtomicU64::new(0));

        // 模拟实时音频输出线程持续渲染消费 ringbuf（覆盖 Paused / FadingOut / Playing 全部状态）
        let stop_render_t = stop_render.clone();
        let non_zero_t = non_zero_samples.clone();
        let render_thread = std::thread::spawn(move || {
            let mut buf = vec![0.0f32; 512 * 2];
            while !stop_render_t.load(Ordering::Acquire) {
                kernel.render_stereo_f32(&mut buf);
                let active_cnt = buf.iter().filter(|&&s| s.abs() > 0.001).count() as u64;
                if active_cnt > 0 {
                    non_zero_t.fetch_add(active_cnt, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(4));
            }
        });

        // 模拟无阻塞解码与 Seek 合并主循环线程
        let rt_dec = rt_shared.clone();
        let timing_dec = timing.clone();
        let decoder_thread = std::thread::spawn(move || {
            let mut active_playing = false;
            let mut eof_flushed = false;
            let mut decoded = Vec::with_capacity(4096);
            let mut resampled = Vec::with_capacity(4096);
            let mut queued_cmd: Option<EngineCommand> = None;

            loop {
                let should_decode = active_playing && !eof_flushed;
                let cmd = if let Some(c) = queued_cmd.take() {
                    Some(c)
                } else if should_decode {
                    cmd_rx.try_recv().ok()
                } else {
                    cmd_rx.recv().ok()
                };

                if let Some(c) = cmd {
                    match c {
                        EngineCommand::Play => {
                            active_playing = true;
                            rt_dec.request_play(FADE_IN_PLAY_MS);
                        }
                        EngineCommand::Pause => {
                            active_playing = false;
                            rt_dec.request_pause(FADE_OUT_PAUSE_MS);
                        }
                        EngineCommand::Seek {
                            position_ms,
                            seq,
                            seek_gen,
                        } => {
                            let (pos, final_seq, _, next) =
                                coalesce_queued_seeks(position_ms, seq, seek_gen, &cmd_rx, &rt_dec);
                            queued_cmd = next;
                            eof_flushed = false;
                            let actual = decoder.seek(pos).unwrap_or(pos);
                            resampler.reset();
                            rt_dec.reset_playback_counters();
                            if active_playing {
                                rt_dec.request_play(FADE_IN_SEEK_MS);
                            } else {
                                rt_dec.request_hard_stop();
                            }
                            rt_dec.bump_generation();
                            timing_dec.finish_pending(final_seq, actual);
                        }
                        EngineCommand::Shutdown => break,
                        _ => {}
                    }
                    continue;
                }

                if pcm_prod.vacant_len() < 4096 {
                    if let Ok(c) = cmd_rx.recv_timeout(Duration::from_millis(5)) {
                        queued_cmd = Some(c);
                    }
                    continue;
                }

                match decoder.next_stereo_chunk(&mut decoded) {
                    Ok(true) => {
                        resampler
                            .process_interleaved(&decoded, &mut resampled)
                            .expect("resample");
                        let _ = pcm_prod.push_slice(&resampled);
                    }
                    Ok(false) => {
                        eof_flushed = true;
                        rt_dec.decoder_eof.store(true, Ordering::Release);
                    }
                    Err(_) => break,
                }
            }
        });

        let send_seek = |ms: u64, gen: u64| {
            let seq = timing.begin_pending(ms);
            cmd_tx
                .send(EngineCommand::Seek {
                    position_ms: ms,
                    seq,
                    seek_gen: gen,
                })
                .expect("send seek");
            seq
        };

        // 1. 暂停态连续 Seek 5 次 -> 不死锁、最后一次准确落位
        for i in 1..=5u64 {
            send_seek(i * 2_000, i);
        }
        std::thread::sleep(Duration::from_millis(40));
        let (paused_pos, _) = timing.read_position_with_seq(&rt_shared);
        assert!(
            (9_500..=10_500).contains(&paused_pos),
            "paused seek should settle near 10000ms, got {paused_pos}"
        );

        // 2. 启动播放后连续高频拖拽/触发 25 次 Seek -> 合并且不卡死
        cmd_tx.send(EngineCommand::Play).expect("play");
        std::thread::sleep(Duration::from_millis(30));
        for i in 0..25u64 {
            send_seek((i * 1_100) % 28_000, 10 + i);
        }

        // 3. 紧接着贴近曲尾 Seek（duration_ms & duration_ms - 5ms），再立刻拉回 5_000ms
        send_seek(info.duration_ms, 50);
        send_seek(info.duration_ms.saturating_sub(5), 51);
        let final_seq = send_seek(5_000, 52);

        non_zero_samples.store(0, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(120));

        let (live_pos, live_seq) = timing.read_position_with_seq(&rt_shared);
        assert_eq!(live_seq, final_seq);
        assert!(
            !timing.pending_active.load(Ordering::Acquire),
            "pending_active must clear after final seek settles"
        );
        assert!(
            (5_000..7_000).contains(&live_pos),
            "playback should advance smoothly past 5000ms, got {live_pos}"
        );
        assert!(
            non_zero_samples.load(Ordering::Relaxed) > 0,
            "audio callback must continue outputting non-zero PCM after high-frequency seeks"
        );
        assert!(
            !rt_shared.playback_finished.load(Ordering::Acquire),
            "seeking back from near EOF must not trigger spurious playback_finished"
        );

        cmd_tx.send(EngineCommand::Shutdown).expect("shutdown");
        decoder_thread.join().expect("decoder thread clean exit");
        stop_render.store(true, Ordering::Release);
        render_thread.join().expect("render thread clean exit");
    }
}
