//! 音频音源抽象层（支持本地文件、内建试音、以及 Step 4 “边听边存”渐进式缓存流）。
//!
//! Windows 文件共享防坑设计：
//! - `ProgressiveCacheHandle` 直接顺序写入最终目标缓存路径，读写句柄各自独立打开，
//!   在 Windows 上默认携带共享读/写标志，绝不在解码读取期间执行 `rename` 引发 `os error 32`；
//! - 仅在下载 100% 完成后由上层写入 SQLite `cache_entries`；未完成取消时释放句柄并清理残留。

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use symphonia::core::io::MediaSource;
use symphonia::core::probe::Hint;

/// 渐进式音频流单次无进展最大等待时长（超时后主动中止报错，杜绝解码线程永久假死）
pub const PROGRESSIVE_STALL_TIMEOUT: Duration = Duration::from_secs(15);
const PROGRESSIVE_POLL_SLICE: Duration = Duration::from_millis(200);
pub const SEEK_INTERRUPTED_MARKER: &str = "progressive_seek_interrupted";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitOutcome {
    Ready,
    Cancelled,
    SeekInterrupted,
    Failed,
    TimedOut,
}

#[derive(Debug, Clone)]
pub enum AudioSource {
    /// 本地磁盘音频文件（或已 100% 完整落盘的在线缓存文件，秒开零流量）
    LocalFile(PathBuf),
    /// 纯 Rust 实时合成的多声部柔和测试乐段
    BuiltInTestTone {
        duration_secs: u32,
        sample_rate: u32,
    },
    /// 边听边存渐进式缓存源（下载达到起播缓冲即刻送入 symphonia 解码）
    ProgressiveCache(Arc<ProgressiveCacheHandle>),
}

/// 渐进式流式下载与解码器之间的共享同步状态
#[derive(Debug)]
pub struct ProgressiveCacheHandle {
    pub file_path: PathBuf,
    pub extension: String,
    pub downloaded_bytes: AtomicU64,
    pub total_bytes: AtomicU64,
    pub completed: AtomicBool,
    pub failed: AtomicBool,
    pub cancelled: AtomicBool,
    /// Seek 指令发出时同步置位，毫秒级唤醒阻塞在 `read()` 中的旧读取等待而不销毁当前歌曲下载
    pub seek_interrupt: AtomicBool,
    wait_signal: (Mutex<u64>, Condvar),
}

impl ProgressiveCacheHandle {
    pub fn new(file_path: PathBuf, extension: String, total_bytes: u64) -> Arc<Self> {
        Arc::new(Self {
            file_path,
            extension,
            downloaded_bytes: AtomicU64::new(0),
            total_bytes: AtomicU64::new(total_bytes),
            completed: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            seek_interrupt: AtomicBool::new(false),
            wait_signal: (Mutex::new(0), Condvar::new()),
        })
    }

    pub fn notify_all(&self) {
        let (lock, cvar) = &self.wait_signal;
        if let Ok(mut gen) = lock.lock() {
            *gen = gen.wrapping_add(1);
            cvar.notify_all();
        }
    }

    pub fn advance_downloaded(&self, new_total_written: u64) {
        self.downloaded_bytes
            .store(new_total_written, Ordering::Release);
        self.notify_all();
    }

    pub fn mark_completed(&self, final_size: u64) {
        self.downloaded_bytes.store(final_size, Ordering::Release);
        if self.total_bytes.load(Ordering::Acquire) == 0 {
            self.total_bytes.store(final_size, Ordering::Release);
        }
        self.completed.store(true, Ordering::Release);
        self.notify_all();
    }

    pub fn mark_failed(&self) {
        self.failed.store(true, Ordering::Release);
        self.notify_all();
    }

    pub fn mark_cancelled(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.notify_all();
    }

    pub fn request_seek_interrupt(&self) {
        self.seek_interrupt.store(true, Ordering::Release);
        self.notify_all();
    }

    pub fn clear_seek_interrupt(&self) {
        self.seek_interrupt.store(false, Ordering::Release);
    }

    /// 带超时与即时取消保护的等待（每 200ms 轮询检查取消/失败/无进展超时，严禁无超时阻塞）
    pub fn wait_until_available_with_timeout(
        &self,
        min_bytes: u64,
        stall_timeout: Duration,
    ) -> WaitOutcome {
        let (lock, cvar) = &self.wait_signal;
        let Ok(mut guard) = lock.lock() else {
            return WaitOutcome::Failed;
        };

        let mut last_downloaded = self.downloaded_bytes.load(Ordering::Acquire);
        let mut last_progress_at = Instant::now();

        loop {
            if self.cancelled.load(Ordering::Acquire) {
                return WaitOutcome::Cancelled;
            }
            if self.seek_interrupt.load(Ordering::Acquire) {
                return WaitOutcome::SeekInterrupted;
            }
            let downloaded = self.downloaded_bytes.load(Ordering::Acquire);
            if downloaded >= min_bytes {
                return WaitOutcome::Ready;
            }
            if self.completed.load(Ordering::Acquire) {
                return WaitOutcome::Ready;
            }
            if self.failed.load(Ordering::Acquire) {
                return WaitOutcome::Failed;
            }

            if downloaded > last_downloaded {
                last_downloaded = downloaded;
                last_progress_at = Instant::now();
            } else if last_progress_at.elapsed() >= stall_timeout {
                drop(guard);
                eprintln!(
                    "[audio/source] progressive wait stalled >{}s (need={min_bytes}, got={downloaded})",
                    stall_timeout.as_secs()
                );
                self.mark_failed();
                return WaitOutcome::TimedOut;
            }

            let remaining = stall_timeout.saturating_sub(last_progress_at.elapsed());
            let slice = PROGRESSIVE_POLL_SLICE.min(remaining.max(Duration::from_millis(10)));
            match cvar.wait_timeout(guard, slice) {
                Ok((next_guard, _)) => guard = next_guard,
                Err(_) => return WaitOutcome::Failed,
            }
        }
    }

    /// 等待直到已下载字节超过 `min_bytes` 或结束/失败/取消/超时
    pub fn wait_until_available(&self, min_bytes: u64) -> bool {
        matches!(
            self.wait_until_available_with_timeout(min_bytes, PROGRESSIVE_STALL_TIMEOUT),
            WaitOutcome::Ready
        )
    }
}

/// 实现 `symphonia::core::io::MediaSource` 的渐进式缓存只读视图
pub struct ProgressiveMediaSource {
    handle: Arc<ProgressiveCacheHandle>,
    file: File,
    cursor: u64,
}

impl ProgressiveMediaSource {
    pub fn open(handle: Arc<ProgressiveCacheHandle>) -> Result<Self, String> {
        let file = File::open(&handle.file_path)
            .map_err(|e| format!("打开渐进式缓存文件失败: {e}"))?;
        Ok(Self {
            handle,
            file,
            cursor: 0,
        })
    }
}

impl Read for ProgressiveMediaSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }

        loop {
            if self.handle.cancelled.load(Ordering::Acquire) {
                return Ok(0);
            }
            if self.handle.seek_interrupt.load(Ordering::Acquire) {
                return Err(io::Error::other(SEEK_INTERRUPTED_MARKER));
            }

            let downloaded = self.handle.downloaded_bytes.load(Ordering::Acquire);
            if downloaded > self.cursor {
                let avail = (downloaded - self.cursor) as usize;
                let to_read = buf.len().min(avail);
                self.file.seek(SeekFrom::Start(self.cursor))?;
                let n = self.file.read(&mut buf[..to_read])?;
                self.cursor += n as u64;
                if n > 0 {
                    return Ok(n);
                }
            }

            if self.handle.completed.load(Ordering::Acquire) {
                return Ok(0);
            }
            if self.handle.failed.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "流式音频下载中断",
                ));
            }

            match self
                .handle
                .wait_until_available_with_timeout(self.cursor.saturating_add(1), PROGRESSIVE_STALL_TIMEOUT)
            {
                WaitOutcome::Ready => continue,
                WaitOutcome::Cancelled => return Ok(0),
                WaitOutcome::SeekInterrupted => {
                    return Err(io::Error::other(SEEK_INTERRUPTED_MARKER));
                }
                WaitOutcome::Failed => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "流式音频下载中断",
                    ));
                }
                WaitOutcome::TimedOut => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "流式音频缓冲超时，已自动中止",
                    ));
                }
            }
        }
    }
}

impl Seek for ProgressiveMediaSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        if self.handle.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "音源已取消"));
        }
        if self.handle.seek_interrupt.load(Ordering::Acquire) {
            return Err(io::Error::other(SEEK_INTERRUPTED_MARKER));
        }

        let known_len = || -> u64 {
            let total = self.handle.total_bytes.load(Ordering::Acquire);
            if total > 0 {
                total
            } else {
                self.handle.downloaded_bytes.load(Ordering::Acquire)
            }
        };

        let target: i64 = match pos {
            SeekFrom::Start(offset) => offset as i64,
            SeekFrom::Current(delta) => (self.cursor as i64).saturating_add(delta),
            SeekFrom::End(delta) => {
                // 若总字节未知，带超时温和等待下载结束获取精确末尾，绝不永久阻塞
                if self.handle.total_bytes.load(Ordering::Acquire) == 0 {
                    match self
                        .handle
                        .wait_until_available_with_timeout(u64::MAX, PROGRESSIVE_STALL_TIMEOUT)
                    {
                        WaitOutcome::Ready => {}
                        WaitOutcome::Cancelled => {
                            return Err(io::Error::new(io::ErrorKind::Interrupted, "音源已取消"));
                        }
                        WaitOutcome::SeekInterrupted => {
                            return Err(io::Error::other(SEEK_INTERRUPTED_MARKER));
                        }
                        WaitOutcome::Failed => {
                            return Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "流式音频下载中断",
                            ));
                        }
                        WaitOutcome::TimedOut => {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "等待音频流长度超时",
                            ));
                        }
                    }
                }
                (known_len() as i64).saturating_add(delta)
            }
        };

        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid negative seek position",
            ));
        }

        let target_u64 = target as u64;
        // 若目标超出已下载位置，带超时温和等待缓冲到达该位置（或下载完成/取消）
        if target_u64 > self.handle.downloaded_bytes.load(Ordering::Acquire)
            && !self.handle.completed.load(Ordering::Acquire)
        {
            match self.handle.wait_until_available_with_timeout(
                target_u64.saturating_add(4096),
                PROGRESSIVE_STALL_TIMEOUT,
            ) {
                WaitOutcome::Ready => {}
                WaitOutcome::Cancelled => {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "音源已取消"));
                }
                WaitOutcome::SeekInterrupted => {
                    return Err(io::Error::other(SEEK_INTERRUPTED_MARKER));
                }
                WaitOutcome::Failed => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "流式音频下载中断",
                    ));
                }
                WaitOutcome::TimedOut => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "跳转目标缓冲超时",
                    ));
                }
            }
        }

        let max_len = known_len();
        let clamped = if max_len > 0 {
            target_u64.min(max_len)
        } else {
            target_u64
        };
        self.cursor = clamped;
        let _ = self.file.seek(SeekFrom::Start(clamped));
        Ok(clamped)
    }
}

impl MediaSource for ProgressiveMediaSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        let total = self.handle.total_bytes.load(Ordering::Acquire);
        if total > 0 {
            Some(total)
        } else if self.handle.completed.load(Ordering::Acquire) {
            Some(self.handle.downloaded_bytes.load(Ordering::Acquire))
        } else {
            None
        }
    }
}

pub fn open_local_media_source(path: &Path) -> Result<(Box<dyn MediaSource>, Hint), String> {
    let file = File::open(path)
        .map_err(|err| format!("无法打开音频文件 {}: {err}", path.display()))?;

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(&ext.to_ascii_lowercase());
    }

    Ok((Box::new(file), hint))
}

pub fn open_progressive_media_source(
    handle: Arc<ProgressiveCacheHandle>,
) -> Result<(Box<dyn MediaSource>, Hint), String> {
    let mut hint = Hint::new();
    if !handle.extension.is_empty() {
        hint.with_extension(&handle.extension.to_ascii_lowercase());
    }
    let src = ProgressiveMediaSource::open(handle)?;
    Ok((Box::new(src), hint))
}

pub fn is_supported_audio_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "flac" | "mp3" | "wav" | "m4a" | "aac" | "ogg" | "alac" | "aiff" | "aif"
    )
}

/// 识别专有 DRM 加密音频后缀（严格遵循正版合规红线：绝不破解，仅友好跳过提示）
pub fn is_proprietary_encrypted_extension(path: &Path) -> Option<String> {
    let ext = path.extension().and_then(|e| e.to_str())?.to_ascii_lowercase();
    if matches!(
        ext.as_str(),
        "mflac" | "mgg" | "qmcflac" | "qmc0" | "qmc3" | "qmcogg" | "ncm" | "kgm" | "kwm"
    ) {
        Some(format!(".{ext}"))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progressive_wait_unblocks_immediately_on_cancel_and_timeout() {
        let handle = ProgressiveCacheHandle::new(PathBuf::from("dummy.flac"), "flac".into(), 1024);

        // 1. 取消唤醒必须在毫秒级返回 Cancelled
        let h_cancel = handle.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            h_cancel.mark_cancelled();
        });
        let started = Instant::now();
        let res = handle.wait_until_available_with_timeout(512, Duration::from_secs(5));
        let _ = t.join();
        assert_eq!(res, WaitOutcome::Cancelled);
        assert!(started.elapsed() < Duration::from_millis(400));

        // 2. 无数据超时后自动返回 TimedOut 并置 failed，绝不死锁
        let handle_timeout =
            ProgressiveCacheHandle::new(PathBuf::from("dummy2.flac"), "flac".into(), 1024);
        let res_timeout =
            handle_timeout.wait_until_available_with_timeout(512, Duration::from_millis(80));
        assert_eq!(res_timeout, WaitOutcome::TimedOut);
        assert!(handle_timeout.failed.load(Ordering::Acquire));
    }
}
