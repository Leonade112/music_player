//! Step 2 纯 Rust 高品质音频播放引擎。
//!
//! 四段式无锁架构：
//! - `source`: 本地文件 / 内建合成试音抽象，预留 Step 4 渐进式流式缓存源接口
//! - `decoder`: `symphonia` 多格式无损/有损解码 + `rubato 0.16` 智能重采样（同采样率直通）
//! - `output`: `cpal` 跨平台共享输出 + Windows `wasapi` 事件驱动独占输出（Bit-Perfect，不支持自动优雅回退）
//! - `spectrum`: `rustfft` 2048 点 Hann 窗对数频谱与快升慢降平滑（窗口销毁至托盘时自动跳过零开销）
//! - `metadata`: `lofty` 本地音频元数据、采样率/位深规格与内嵌封面解析
//! - `loudness`: 纯 Rust EBU R128 / ITU-R BS.1770-4 K 加权响度测量与柔和防削波限幅
//! - `engine`: 控制分发、解码线程与遥测频谱线程总控

pub mod decoder;
pub mod engine;
pub mod loudness;
pub mod metadata;
pub mod output;
pub mod source;
pub mod spectrum;
