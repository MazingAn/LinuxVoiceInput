//! AudioInput 端口与音频基础设施。
//!
//! - 实时铁律：采集回调路径只做「写无锁 SPSC 环形缓冲」，不分配 / 不加锁 /
//!   无系统调用；重采样、混音、VAD 全部在消费线程。
//! - 环形缓冲溢出策略：丢弃最新样本并计数（听写场景新语音优先）。
//! - 共享工具：[`resample_to_16k`] 线性重采样（引擎与采集适配共用）。
//!
//! 发行版适配：本端口只约定「交付 16kHz mono 分块」这一件事。
//! PipeWire 与 PulseAudio 都兼容 libpulse 客户端 API，故当前
//! lvi-platform-x11 的 MicInput 走 libpulse 即覆盖主流发行版；
//! 无声音服务的最小系统可另写 ALSA 直连实现，调用方不感知。

use serde::{Deserialize, Serialize};
use crossbeam_channel::Sender;
use std::sync::Arc;

pub const TARGET_SR: u32 = 16_000;

#[derive(Debug)]
pub enum AudioError {
    /// 设备不可用（缺失、被独占、参数不支持）。
    DeviceUnavailable(String),
    /// 流运行中错误。
    StreamError(String),
}

impl core::fmt::Display for AudioError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            AudioError::DeviceUnavailable(s) => write!(f, "音频设备不可用: {s}"),
            AudioError::StreamError(s) => write!(f, "音频流错误: {s}"),
        }
    }
}

/// 采集溢出计数（可观测性：丢样本应可见而非无声）。
#[derive(Debug, Default)]
pub struct OverflowCounter(pub Arc<std::sync::atomic::AtomicU64>);

impl OverflowCounter {
    pub fn new() -> Self {
        Self(Arc::new(std::sync::atomic::AtomicU64::new(0)))
    }
    pub fn bump(&self) {
        self.0
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    pub fn get(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// AudioInput 端口：采集实现的可替换边界。
/// 实现方保证：16kHz mono 分块经 `tx` 交付（每块约 1024 样本），
/// 回调路径只写 SPSC 环形缓冲，`stop` 后不再交付。
/// `is_alive` 必须如实上报后台线程状态——协调方据此在设备失效时
/// 结束会话，而不是留下一个永远不出音频的假录音。
pub trait AudioInput {
    fn start(&mut self, tx: Sender<Vec<f32>>) -> Result<(), AudioError>;
    fn stop(&mut self) -> Result<(), AudioError>;
    fn overflow(&self) -> u64;
    /// 采集线程是否存活。默认 true：无后台线程的实现恒可用。
    /// 采集线程意外死亡（设备拔出等）时返回 false，协调方据此结束会话。
    fn is_alive(&self) -> bool {
        true
    }
}

/// 任意采样率/声道到 16kHz mono 的线性转换（消费线程专用，禁入实时回调）。
pub fn to_target_mono(samples: &[f32], channels: u16, sr: u32) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }
    let mono: Vec<f32> = if channels <= 1 {
        samples.to_vec()
    } else {
        let ch = channels as usize;
        samples
            .chunks_exact(ch)
            .map(|frame| frame.iter().sum::<f32>() / ch as f32)
            .collect()
    };
    // 未知采样率不重采样（原样返回），避免 sr=0 时除零式发散
    if sr == 0 {
        return mono;
    }
    resample_to_16k(&mono, sr)
}

/// 线性插值重采样到 16kHz。
pub fn resample_to_16k(samples: &[f32], sr: u32) -> Vec<f32> {
    if sr == TARGET_SR || samples.is_empty() {
        return samples.to_vec();
    }
    let ratio = f64::from(TARGET_SR) / f64::from(sr);
    let out_len = ((samples.len() as f64) * ratio).round() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src = i as f64 / ratio;
        let i0 = (src.floor() as usize).min(samples.len() - 1);
        let i1 = (i0 + 1).min(samples.len() - 1);
        let frac = (src - i0 as f64) as f32;
        out.push(samples[i0] * (1.0 - frac) + samples[i1] * frac);
    }
    out
}

/// 采集配置标识（清单/日志用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    pub name: String,
    pub sample_rate: u32,
    pub channels: u16,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 混音降采样_立体声到单声道16k() {
        // 8kHz 立体声 2 帧 → 16kHz 单声道 4 样本
        let s = vec![0.0, 1.0, 0.5, 0.5];
        let out = to_target_mono(&s, 2, 8_000);
        assert_eq!(out.len(), 4);
        assert!((out[0] - 0.5).abs() < 1e-6); // 帧均值
    }

    #[test]
    fn 重采样_16k直通() {
        let s = vec![0.1, 0.2];
        assert_eq!(resample_to_16k(&s, 16_000).len(), 2);
    }

    #[test]
    fn 重采样_48k整窗恰好1024() {
        // mic 采集适配的交付窗口契约：3072 个 48kHz 样本 → 恰好 1024 个 16kHz
        // 样本。窗长必须为降采样因子 3 的整数倍，否则逐窗重采样丢余数、相位漂移。
        let s = vec![0.25f32; 3 * 1024];
        let out = to_target_mono(&s, 1, 48_000);
        assert_eq!(out.len(), 1024);
        assert!(out.iter().all(|&x| (x - 0.25).abs() < 1e-6));
    }

    #[test]
    fn 畸形参数不panic() {
        // sr=0（未知采样率）：混音后原样返回，不发散
        // （3 个样本按立体声成帧 [0.5,-0.5]→0.0，尾样本不成帧丢弃）
        let out = to_target_mono(&[0.5, -0.5, 0.5], 2, 0);
        assert_eq!(out, vec![0.0]);
        // channels=0：按单声道透传，不触发 chunks_exact(0) panic
        let out = to_target_mono(&[0.25, 0.75], 0, 16_000);
        assert_eq!(out, vec![0.25, 0.75]);
        // 空输入
        assert!(to_target_mono(&[], 2, 48_000).is_empty());
    }
}
