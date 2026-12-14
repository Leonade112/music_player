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
use crate::audio::output::{
    enumerate_output_devices, open_output_stream, probe_output_target, AudioDeviceInfo,
    AudioRtShared, OutputStreamHandle, FADE_IN_PLAY_MS, FADE_IN_SEEK_MS, FADE_OUT_PAUSE_MS,
};
use crate::audio::source::{AudioSource, ProgressiveCacheHandle, SEEK_INTERRUPTED_MARKER};
use crate::audio::spectrum::{SpectrumAnalyzer, SPECTRUM_BANDS};
use crate::core::state::{AppState, PlaybackTickPayload, SpectrumFramePayload};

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
        }
    }
}

pub enum EngineCommand {
    LoadAndPlay {
        source: AudioSource,
        track_id: String,
        start_playing: bool,
        seq: u64,
    },
    Play,
    Pause,
    Seek {
        position_ms: u64,
        seq: u64,
    },
    SetVolume(f32),
    SetOutputConfig(AudioOutputConfig),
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

    fn interrupt_active_progressive_for_seek(&self) {
        if let Ok(guard) = self.active_progressive.lock() {
            if let Some(curr) = guard.as_ref() {
                curr.request_seek_interrupt();
            }
        }
    }

    pub fn load_and_play(
        &self,
        source: AudioSource,
        track_id: String,
        start_playing: bool,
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
        // 若解码线程正阻塞在渐进式流等待中，立即唤醒以便第一时间执行最新 Seek
        self.interrupt_active_progressive_for_seek();
        // Seek 受理瞬间同步递增 seq 并挂起目标进度，阻断旧帧回推
        let seq = self.timing.begin_pending(position_ms);
        let _ = self.cmd_tx.send(EngineCommand::Seek { position_ms, seq });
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

    /// 供设置弹窗“重置音频引擎”兜底按钮调用：打断挂起等待并强制销毁重建音频输出流
    pub fn reset_engine(&self) {
        self.interrupt_active_progressive_for_seek();
        let _ = self.cmd_tx.send(EngineCommand::ResetEngine);
    }

    /// 主动“不喜欢”切歌时触发 180ms 柔滑渐弱，消除直接硬切带来的突兀听感
    pub fn fade_out_for_switch(&self) {
        self.rt_shared.request_pause(180);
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
    output: Option<ActiveOutput>,
    decoder: Option<ActiveDecoder>,
    resampler: Option<AdaptiveResampler>,
    current_source: Option<AudioSource>,
    current_track_id: Option<String>,
    active_playing: bool,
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
            self.clear_current_progressive_seek_interrupt();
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
            self.eof_flushed = false;
            self.rt_shared.reset_playback_counters();
            self.rt_shared.bump_generation();
            if let Some(seq) = reopen_seq {
                self.timing.finish_pending(seq, actual_ms);
            }
            if was_playing {
                self.rt_shared.request_play(FADE_IN_SEEK_MS);
            }
        }

        self.refresh_pipeline_info(None);
    }

    fn clear_current_progressive_seek_interrupt(&self) {
        if let Some(AudioSource::ProgressiveCache(ref handle)) = self.current_source {
            handle.clear_seek_interrupt();
        }
    }

    fn handle_load_and_play(
        &mut self,
        source: AudioSource,
        track_id: String,
        start_playing: bool,
        seq: u64,
    ) {
        self.rt_shared.request_hard_stop();
        self.pending_push.clear();
        self.pending_offset = 0;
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
            h.clear_seek_interrupt();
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

        self.decoder = Some(decoder);
        self.resampler = Some(resampler);
        self.current_source = Some(source);
        self.current_track_id = Some(track_id);
        self.active_playing = start_playing;
        if start_playing {
            self.rt_shared.request_play(FADE_IN_PLAY_MS);
        } else {
            self.rt_shared.request_hard_stop();
        }

        self.refresh_pipeline_info(None);
    }

    fn handle_seek(&mut self, target_ms: u64, seq: u64) {
        self.clear_current_progressive_seek_interrupt();

        let Some(decoder) = &mut self.decoder else {
            self.timing.finish_pending(seq, target_ms);
            return;
        };

        match decoder.seek(target_ms) {
            Ok(actual_ms) => {
                if let Some(resampler) = &mut self.resampler {
                    resampler.reset();
                }
                self.pending_push.clear();
                self.pending_offset = 0;
                self.eof_flushed = false;
                // 先递增代际计数让实时回调立刻丢弃旧帧，再重置已播帧计数，Seek 后执行短促 50ms 柔滑渐强
                self.rt_shared.bump_generation();
                self.rt_shared.reset_playback_counters();
                if self.active_playing {
                    self.rt_shared.request_play(FADE_IN_SEEK_MS);
                }
                // 仅在无更新的 Seek 命令排队时解除挂起态
                self.timing.finish_pending(seq, actual_ms);
            }
            Err(err) => {
                eprintln!("[audio/engine] seek failed: {err}");
                self.timing.finish_pending(seq, target_ms);
            }
        }
    }

    fn handle_stop(&mut self, seq: u64) {
        self.active_playing = false;
        self.rt_shared.request_hard_stop();
        self.rt_shared.reset_playback_counters();
        self.rt_shared.reset_cumulative_listened();
        self.rt_shared.bump_generation();
        self.timing.finish_pending(seq, 0);
        self.pending_push.clear();
        self.pending_offset = 0;
        self.eof_flushed = false;
        self.decoder = None;
        self.resampler = None;
        self.current_source = None;
        self.refresh_pipeline_info(None);
    }

    /// 推入尽可能多的已解码/重采样 PCM 到无锁环形缓冲；返回 true 表示缓冲仍有空间可继续解码
    fn pump_audio_chunk(&mut self) -> bool {
        let Some(output) = &mut self.output else {
            return false;
        };

        // 先把上次未完全塞入环形队列的残留样本推完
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
        }

        if self.eof_flushed {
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
                if let Err(err) =
                    resampler.process_interleaved(&self.decoded_scratch, &mut self.resampled_scratch)
                {
                    self.record_error(err);
                    self.active_playing = false;
                    self.rt_shared.request_hard_stop();
                    return false;
                }
                if !self.resampled_scratch.is_empty() {
                    let written = output.pcm_prod.push_slice(&self.resampled_scratch);
                    if written < self.resampled_scratch.len() {
                        self.pending_push
                            .extend_from_slice(&self.resampled_scratch[written..]);
                        self.pending_offset = 0;
                        return false;
                    }
                }
                true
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
                // 解码 EOF：先冲刷重采样器尾帧，再标记 decoder_eof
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
                self.eof_flushed = true;
                self.rt_shared.decoder_eof.store(true, Ordering::Release);
                false
            }
            Err(err) => {
                let seek_interrupted = matches!(
                    &self.current_source,
                    Some(AudioSource::ProgressiveCache(handle))
                        if handle.seek_interrupt.load(Ordering::Acquire)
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
        output: None,
        decoder: None,
        resampler: None,
        current_source: None,
        current_track_id: None,
        active_playing: false,
        eof_flushed: false,
        decoded_scratch: Vec::with_capacity(8192),
        resampled_scratch: Vec::with_capacity(8192),
        pending_push: Vec::with_capacity(8192),
        pending_offset: 0,
        last_watchdog_check: Instant::now(),
        last_watchdog_rebuild: None,
    };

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

        let cmd = if should_decode {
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
                } => ctx.handle_load_and_play(source, track_id, start_playing, seq),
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
                EngineCommand::Seek { position_ms, seq } => ctx.handle_seek(position_ms, seq),
                EngineCommand::SetVolume(vol) => ctx.rt_shared.set_volume(vol),
                EngineCommand::SetOutputConfig(cfg) => {
                    ctx.output_config = cfg;
                    ctx.force_reopen_output(false);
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

        // 持续解码填充无锁环形队列；若队列已充裕则轻眠 5ms 等待音频回调消费
        if !ctx.pump_audio_chunk() {
            std::thread::sleep(Duration::from_millis(5));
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
