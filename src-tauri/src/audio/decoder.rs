//! 基于 `symphonia` + `rubato 0.16` 的解码与智能重采样管线。
//!
//! 设计要点：
//! - 支持 FLAC / MP3 / AAC / M4A(ISOMP4) / OGG(Vorbis) / WAV / PCM / ALAC；
//! - 统一将任意位深（16/24/32bit 整型或浮点）与任意声道数规范化为交错立体声 `f32`；
//! - 当源采样率 == 输出设备采样率时直接旁路（Bypass），零重采样损耗；
//! - 采样率不一致时通过 `rubato::SincFixedIn<f32>` 高质量重采样，EOF 时安全冲刷尾部缓冲；
//! - 内建纯 Rust 多声部悦耳和弦合成测试源，支持 Seek 与真实频谱输出。

use std::f32::consts::PI;

use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder, DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::{Time, TimeBase};

use crate::audio::source::{
    open_local_media_source, open_progressive_media_source, AudioSource, SEEK_INTERRUPTED_MARKER,
};

const RESAMPLER_CHUNK_FRAMES: usize = 1024;
const STEREO_CHANNELS: usize = 2;

#[derive(Debug, Clone)]
pub struct DecodedStreamInfo {
    pub source_sample_rate: u32,
    pub bit_depth: Option<u8>,
    pub duration_ms: u64,
    pub format_label: String,
}

pub enum ActiveDecoder {
    Symphonia(Box<SymphoniaDecoder>),
    BuiltInTone(BuiltInToneGenerator),
}

impl ActiveDecoder {
    pub fn open(source: &AudioSource) -> Result<(Self, DecodedStreamInfo), String> {
        match source {
            AudioSource::LocalFile(path) => {
                let (media_source, hint) = open_local_media_source(path)?;
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("AUDIO")
                    .to_ascii_uppercase();
                let decoder = SymphoniaDecoder::open_from_media(media_source, hint, ext)?;
                let info = decoder.stream_info();
                Ok((Self::Symphonia(Box::new(decoder)), info))
            }
            AudioSource::ProgressiveCache(handle) => {
                let ext = if handle.extension.is_empty() {
                    "AUDIO".to_string()
                } else {
                    handle.extension.to_ascii_uppercase()
                };
                let (media_source, hint) = open_progressive_media_source(handle.clone())?;
                let decoder = SymphoniaDecoder::open_from_media(media_source, hint, ext)?;
                let info = decoder.stream_info();
                Ok((Self::Symphonia(Box::new(decoder)), info))
            }
            AudioSource::BuiltInTestTone {
                duration_secs,
                sample_rate,
            } => {
                let gen = BuiltInToneGenerator::new(*duration_secs, *sample_rate);
                let info = gen.stream_info();
                Ok((Self::BuiltInTone(gen), info))
            }
        }
    }

    pub fn stream_info(&self) -> DecodedStreamInfo {
        match self {
            Self::Symphonia(d) => d.stream_info(),
            Self::BuiltInTone(g) => g.stream_info(),
        }
    }

    /// 读取下一段已规范化为立体声交错 `f32` 的 PCM 样本；返回 `Ok(false)` 表示到达 EOF
    pub fn next_stereo_chunk(&mut self, out_interleaved: &mut Vec<f32>) -> Result<bool, String> {
        out_interleaved.clear();
        match self {
            Self::Symphonia(d) => d.next_stereo_chunk(out_interleaved),
            Self::BuiltInTone(g) => Ok(g.next_stereo_chunk(out_interleaved)),
        }
    }

    /// 跳转到指定毫秒位置，返回实际对齐到的毫秒时间戳
    pub fn seek(&mut self, target_ms: u64) -> Result<u64, String> {
        match self {
            Self::Symphonia(d) => d.seek(target_ms),
            Self::BuiltInTone(g) => Ok(g.seek(target_ms)),
        }
    }

    /// 在 Seek 失败或异常恢复时安全复位解码器内部比特池状态
    pub fn reset_state(&mut self) {
        if let Self::Symphonia(d) = self {
            d.reset_state();
        }
    }
}

pub struct SymphoniaDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    sample_rate: u32,
    bit_depth: Option<u8>,
    duration_ms: u64,
    format_label: String,
    sample_buf: Option<SampleBuffer<f32>>,
}

impl SymphoniaDecoder {
    fn open_from_media(
        media_source: Box<dyn MediaSource>,
        hint: Hint,
        format_label: String,
    ) -> Result<Self, String> {
        let mss = MediaSourceStream::new(media_source, Default::default());

        let probed = symphonia::default::get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions {
                    enable_gapless: true,
                    ..Default::default()
                },
                &MetadataOptions::default(),
            )
            .map_err(|err| format!("不支持或损坏的音频容器: {err}"))?;

        let format = probed.format;

        let track = format
            .default_track()
            .or_else(|| {
                format
                    .tracks()
                    .iter()
                    .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            })
            .ok_or_else(|| "音频文件中未找到可解码的音轨".to_string())?;

        let track_id = track.id;
        let codec_params = track.codec_params.clone();
        let sample_rate = codec_params.sample_rate.unwrap_or(44_100);
        let bit_depth = codec_params
            .bits_per_sample
            .or(codec_params.bits_per_coded_sample)
            .map(|b| b as u8);
        let time_base = codec_params.time_base;

        let duration_ms = match (codec_params.n_frames, codec_params.time_base) {
            (Some(frames), Some(tb)) => {
                let time = tb.calc_time(frames);
                (time.seconds * 1_000) + ((time.frac * 1_000.0).round() as u64)
            }
            (Some(frames), None) if sample_rate > 0 => {
                frames.saturating_mul(1_000) / u64::from(sample_rate)
            }
            _ => 0,
        };

        let decoder = symphonia::default::get_codecs()
            .make(&codec_params, &DecoderOptions::default())
            .map_err(|err| format!("初始化音频解码器失败: {err}"))?;

        Ok(Self {
            format,
            decoder,
            track_id,
            time_base,
            sample_rate,
            bit_depth,
            duration_ms,
            format_label,
            sample_buf: None,
        })
    }

    fn stream_info(&self) -> DecodedStreamInfo {
        DecodedStreamInfo {
            source_sample_rate: self.sample_rate,
            bit_depth: self.bit_depth,
            duration_ms: self.duration_ms,
            format_label: self.format_label.clone(),
        }
    }

    fn next_stereo_chunk(&mut self, out_interleaved: &mut Vec<f32>) -> Result<bool, String> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(pkt) => pkt,
                Err(SymphoniaError::IoError(err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(false);
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(err) => return Err(format!("读取数据包失败: {err}")),
            };

            if packet.track_id() != self.track_id {
                continue;
            }

            let decoded = match self.decoder.decode(&packet) {
                Ok(buf) => buf,
                Err(SymphoniaError::DecodeError(_)) => {
                    // 跳过个别损坏帧，避免整曲中断
                    continue;
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(err) => return Err(format!("音频帧解码失败: {err}")),
            };

            let spec = *decoded.spec();
            let channels = spec.channels.count();
            if channels == 0 || decoded.frames() == 0 {
                continue;
            }

            let needed_capacity = decoded.capacity() as u64;
            let buf = self.sample_buf.get_or_insert_with(|| {
                SampleBuffer::<f32>::new(needed_capacity, spec)
            });
            if buf.capacity() < decoded.frames() * channels {
                *buf = SampleBuffer::<f32>::new(needed_capacity, spec);
            }

            buf.copy_interleaved_ref(decoded);
            normalize_to_stereo(buf.samples(), channels, out_interleaved);
            return Ok(true);
        }
    }

    fn reset_state(&mut self) {
        self.decoder.reset();
        self.sample_buf = None;
    }

    fn seek(&mut self, target_ms: u64) -> Result<u64, String> {
        // 避免拖到 100% 曲尾恰好触发 symphonia OutOfRange / UnexpectedEof
        let clamped_ms = if self.duration_ms > 500 {
            target_ms.min(self.duration_ms.saturating_sub(200))
        } else if self.duration_ms > 0 {
            target_ms.min(self.duration_ms)
        } else {
            target_ms
        };

        let make_seek_to = |ms: u64| SeekTo::Time {
            time: Time::new(ms / 1_000, (ms % 1_000) as f64 / 1_000.0),
            track_id: Some(self.track_id),
        };

        let seeked = match self.format.seek(SeekMode::Accurate, make_seek_to(clamped_ms)) {
            Ok(s) => s,
            Err(accurate_err) => {
                let err_str = accurate_err.to_string();
                if err_str.contains(SEEK_INTERRUPTED_MARKER) {
                    self.reset_state();
                    return Err(format!("定位被更新的 Seek 中断: {err_str}"));
                }
                eprintln!(
                    "[audio/seek] Accurate seek({clamped_ms}ms) failed ({err_str}), falling back to Coarse"
                );
                match self.format.seek(SeekMode::Coarse, make_seek_to(clamped_ms)) {
                    Ok(s) => s,
                    Err(coarse_err) => {
                        let coarse_str = coarse_err.to_string();
                        if coarse_str.contains(SEEK_INTERRUPTED_MARKER) {
                            self.reset_state();
                            return Err(format!("定位被更新的 Seek 中断: {coarse_str}"));
                        }
                        // 若贴近曲尾导致 Coarse 仍越界，回退一小步再尝试一次安全定位
                        if clamped_ms > 1_500 {
                            let safer_ms = clamped_ms.saturating_sub(1_500);
                            match self.format.seek(SeekMode::Coarse, make_seek_to(safer_ms)) {
                                Ok(s) => s,
                                Err(retry_err) => {
                                    self.reset_state();
                                    return Err(format!("定位跳转失败: {retry_err}"));
                                }
                            }
                        } else {
                            self.reset_state();
                            return Err(format!("定位跳转失败: {coarse_str}"));
                        }
                    }
                }
            }
        };

        self.reset_state();

        if let Some(tb) = self.time_base {
            let actual_time = tb.calc_time(seeked.actual_ts);
            let actual_ms =
                actual_time.seconds * 1_000 + (actual_time.frac * 1_000.0).round() as u64;
            Ok(actual_ms)
        } else {
            Ok(clamped_ms)
        }
    }
}

/// 将任意声道数的交错 PCM 样本规范化为立体声交错 `f32`
fn normalize_to_stereo(interleaved: &[f32], channels: usize, out: &mut Vec<f32>) {
    match channels {
        1 => {
            out.reserve(interleaved.len() * 2);
            for &s in interleaved {
                out.push(s);
                out.push(s);
            }
        }
        2 => {
            out.extend_from_slice(interleaved);
        }
        ch => {
            let frames = interleaved.len() / ch;
            out.reserve(frames * 2);
            for frame in interleaved.chunks_exact(ch) {
                let mut left = frame[0];
                let mut right = frame[1];
                // 3 声道及以上：将中置（ch2）与环绕声道按 0.707 (-3dB) 合理混入立体声
                if ch >= 3 {
                    let center = frame[2] * 0.707;
                    left += center;
                    right += center;
                }
                if ch >= 6 {
                    left += frame[4] * 0.707;
                    right += frame[5] * 0.707;
                }
                out.push(left.clamp(-1.0, 1.0));
                out.push(right.clamp(-1.0, 1.0));
            }
        }
    }
}

/// 智能重采样器：同采样率直接旁路，跨采样率采用 `rubato 0.16` SincFixedIn
pub struct AdaptiveResampler {
    source_rate: u32,
    target_rate: u32,
    inner: Option<SincFixedIn<f32>>,
    pending_l: Vec<f32>,
    pending_r: Vec<f32>,
    in_chunk: [Vec<f32>; STEREO_CHANNELS],
}

impl AdaptiveResampler {
    pub fn new(source_rate: u32, target_rate: u32) -> Result<Self, String> {
        if source_rate == target_rate || source_rate == 0 || target_rate == 0 {
            return Ok(Self {
                source_rate,
                target_rate,
                inner: None,
                pending_l: Vec::new(),
                pending_r: Vec::new(),
                in_chunk: [Vec::new(), Vec::new()],
            });
        }

        let params = SincInterpolationParameters {
            sinc_len: 128,
            f_cutoff: 0.95,
            interpolation: SincInterpolationType::Linear,
            oversampling_factor: 128,
            window: WindowFunction::BlackmanHarris2,
        };

        let ratio = target_rate as f64 / source_rate as f64;
        let resampler = SincFixedIn::<f32>::new(
            ratio,
            2.0,
            params,
            RESAMPLER_CHUNK_FRAMES,
            STEREO_CHANNELS,
        )
        .map_err(|err| format!("创建 Rubato 重采样器失败: {err}"))?;

        Ok(Self {
            source_rate,
            target_rate,
            inner: Some(resampler),
            pending_l: Vec::with_capacity(RESAMPLER_CHUNK_FRAMES * 2),
            pending_r: Vec::with_capacity(RESAMPLER_CHUNK_FRAMES * 2),
            in_chunk: [
                Vec::with_capacity(RESAMPLER_CHUNK_FRAMES),
                Vec::with_capacity(RESAMPLER_CHUNK_FRAMES),
            ],
        })
    }

    pub fn is_active(&self) -> bool {
        self.inner.is_some()
    }

    pub fn source_rate(&self) -> u32 {
        self.source_rate
    }

    pub fn target_rate(&self) -> u32 {
        self.target_rate
    }

    pub fn reset(&mut self) {
        self.pending_l.clear();
        self.pending_r.clear();
        self.in_chunk[0].clear();
        self.in_chunk[1].clear();
        if let Some(resampler) = &mut self.inner {
            resampler.reset();
        }
    }

    pub fn process_interleaved(
        &mut self,
        input_interleaved: &[f32],
        output_interleaved: &mut Vec<f32>,
    ) -> Result<(), String> {
        output_interleaved.clear();

        let Some(resampler) = &mut self.inner else {
            // 同采样率零损耗直通（Bypass）
            output_interleaved.extend_from_slice(input_interleaved);
            return Ok(());
        };

        for &[l, r] in input_interleaved.as_chunks::<2>().0 {
            self.pending_l.push(l);
            self.pending_r.push(r);
        }

        while self.pending_l.len() >= resampler.input_frames_next() {
            let need = resampler.input_frames_next();
            self.in_chunk[0].clear();
            self.in_chunk[1].clear();
            self.in_chunk[0].extend(self.pending_l.drain(..need));
            self.in_chunk[1].extend(self.pending_r.drain(..need));

            let out_planar = resampler
                .process(&self.in_chunk, None)
                .map_err(|err| format!("Rubato 重采样处理失败: {err}"))?;

            interleave_stereo_planar(&out_planar, output_interleaved);
        }

        Ok(())
    }

    /// 在文件 EOF 时冲刷重采样器剩余缓冲，确保曲目尾音完整不截断
    pub fn flush_eof(&mut self, output_interleaved: &mut Vec<f32>) -> Result<(), String> {
        output_interleaved.clear();

        let Some(resampler) = &mut self.inner else {
            return Ok(());
        };

        if !self.pending_l.is_empty() {
            self.in_chunk[0].clear();
            self.in_chunk[1].clear();
            self.in_chunk[0].append(&mut self.pending_l);
            self.in_chunk[1].append(&mut self.pending_r);

            let out_planar = resampler
                .process_partial(Some(&self.in_chunk), None)
                .map_err(|err| format!("Rubato 尾帧冲刷失败: {err}"))?;
            interleave_stereo_planar(&out_planar, output_interleaved);
        }

        Ok(())
    }
}

fn interleave_stereo_planar(planar: &[Vec<f32>], out: &mut Vec<f32>) {
    if planar.len() < 2 {
        return;
    }
    let frames = planar[0].len().min(planar[1].len());
    out.reserve(frames * 2);
    for i in 0..frames {
        out.push(planar[0][i]);
        out.push(planar[1][i]);
    }
}

/// 纯 Rust 实时合成的柔和电钢和弦琶音测试音频源（支持 Seek、真实声波与丰富多频段 FFT 频谱）
pub struct BuiltInToneGenerator {
    sample_rate: u32,
    total_frames: u64,
    cursor_frame: u64,
}

impl BuiltInToneGenerator {
    pub fn new(duration_secs: u32, sample_rate: u32) -> Self {
        let sr = sample_rate.max(44_100);
        let dur = duration_secs.max(8);
        Self {
            sample_rate: sr,
            total_frames: u64::from(dur) * u64::from(sr),
            cursor_frame: 0,
        }
    }

    fn stream_info(&self) -> DecodedStreamInfo {
        DecodedStreamInfo {
            source_sample_rate: self.sample_rate,
            bit_depth: Some(32),
            duration_ms: self.total_frames * 1_000 / u64::from(self.sample_rate),
            format_label: "PCM 合成".to_string(),
        }
    }

    fn seek(&mut self, target_ms: u64) -> u64 {
        let target_frame =
            (target_ms.saturating_mul(u64::from(self.sample_rate)) / 1_000).min(self.total_frames);
        self.cursor_frame = target_frame;
        self.cursor_frame * 1_000 / u64::from(self.sample_rate)
    }

    fn next_stereo_chunk(&mut self, out_interleaved: &mut Vec<f32>) -> bool {
        if self.cursor_frame >= self.total_frames {
            return false;
        }

        const CHUNK_FRAMES: u64 = 1024;
        let remaining = self.total_frames - self.cursor_frame;
        let frames = remaining.min(CHUNK_FRAMES) as usize;
        out_interleaved.reserve(frames * 2);

        // 4 个温柔的现代流行和弦进行（Cmaj9 -> Am9 -> Fmaj7 -> G6），每 3 秒切换一次
        const CHORDS: [[f32; 5]; 4] = [
            [130.81, 261.63, 329.63, 392.00, 493.88], // Cmaj7/9
            [110.00, 220.00, 261.63, 329.63, 493.88], // Am9
            [87.31, 174.61, 220.00, 261.63, 329.63],  // Fmaj7
            [98.00, 196.00, 246.94, 329.63, 392.00],  // G6
        ];

        let sr = self.sample_rate as f32;
        let total_secs = self.total_frames as f32 / sr;

        for i in 0..frames {
            let t = (self.cursor_frame + i as u64) as f32 / sr;
            let bar_pos = t / 3.0;
            let chord_idx = (bar_pos.floor() as usize) % CHORDS.len();
            let local_bar_t = t % 3.0;
            let chord = CHORDS[chord_idx];

            // 温柔的钢琴包络（每小节柔起柔落 + 轻快分解琶音触发高频段频谱）
            let pad_env = (local_bar_t / 0.14).min(1.0) * (-local_bar_t * 0.45).exp();
            let arp_step = ((local_bar_t * 2.0).floor() as usize) % 4;
            let arp_local = (local_bar_t * 2.0).fract() * 0.5;
            let arp_env = (arp_local / 0.015).min(1.0) * (-arp_local * 5.2).exp();
            let arp_freq = chord[arp_step + 1] * 2.0;

            let mut left = 0.0f32;
            let mut right = 0.0f32;

            // 低音根音 + 温暖泛音（驱动低频频谱柱）
            let bass_phase = 2.0 * PI * chord[0] * t;
            let bass = (bass_phase.sin() * 0.55 + (bass_phase * 2.0).sin() * 0.16) * pad_env;
            left += bass * 0.38;
            right += bass * 0.38;

            // 中频和弦声部（左右轻微声像扩展）
            for (voice_idx, &freq) in chord.iter().skip(1).enumerate() {
                let p = 2.0 * PI * freq * t;
                let sig = (p.sin() + (p * 2.0).sin() * 0.24 + (p * 3.0).sin() * 0.08) * pad_env;
                let pan = if voice_idx % 2 == 0 { 0.38 } else { 0.62 };
                left += sig * (1.0 - pan) * 0.16;
                right += sig * pan * 0.16;
            }

            // 清亮高频琶音（驱动中高频频谱柱跃动）
            let arp_phase = 2.0 * PI * arp_freq * t;
            let arp_sig =
                (arp_phase.sin() + (arp_phase * 2.0).sin() * 0.35 + (arp_phase * 4.0).sin() * 0.12)
                    * arp_env
                    * 0.24;
            let arp_pan = 0.5 + 0.28 * (t * 1.4).sin();
            left += arp_sig * (1.0 - arp_pan);
            right += arp_sig * arp_pan;

            // 全曲淡入淡出防突兀
            let master_fade = (t / 0.25).min(1.0) * ((total_secs - t) / 0.5).clamp(0.0, 1.0);
            out_interleaved.push((left * master_fade * 0.82).clamp(-0.95, 0.95));
            out_interleaved.push((right * master_fade * 0.82).clamp(-0.95, 0.95));
        }

        self.cursor_frame += frames as u64;
        true
    }
}
