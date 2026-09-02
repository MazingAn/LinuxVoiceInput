//! 定位：音频采集端口（AudioInput）与共享重采样工具。
//!
//! 功能：16kHz mono 分块交付契约；任意采样率/声道到 16kHz 的线性转换。
//!
//! 设计原则：采集回调路径零分配、零加锁、零系统调用，重采样与转换全部
//! 在消费线程；交付窗长必须是重采样因子的整数倍，否则逐窗重采样丢余数、
//! 相位漂移。端口只约定「交付 16kHz mono 分块」一件事，声音服务差异
//! （PipeWire/PulseAudio/裸 ALSA）由各实现自行消化。

use crossbeam_channel::Sender;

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
            AudioError::DeviceUnavailable(s) => write!(f, "audio device unavailable: {s}"),
            AudioError::StreamError(s) => write!(f, "audio stream error: {s}"),
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixdown_stereo_to_mono() {
        // 8kHz 立体声 2 帧 → 16kHz 单声道 4 样本
        let s = vec![0.0, 1.0, 0.5, 0.5];
        let out = to_target_mono(&s, 2, 8_000);
        assert_eq!(out.len(), 4);
        assert!((out[0] - 0.5).abs() < 1e-6); // 帧均值
    }

    #[test]
    fn resample_passthrough_16k() {
        let s = vec![0.1, 0.2];
        assert_eq!(resample_to_16k(&s, 16_000).len(), 2);
    }

    #[test]
    fn resample_48k_window_yields_1024() {
        // capture adapter window contract: 3072 samples at 48kHz -> exactly
        // 1024 at 16kHz; window must be a multiple of the factor 3.
        let s = vec![0.25f32; 3 * 1024];
        let out = to_target_mono(&s, 1, 48_000);
        assert_eq!(out.len(), 1024);
        assert!(out.iter().all(|&x| (x - 0.25).abs() < 1e-6));
    }

    #[test]
    fn malformed_inputs_do_not_panic() {
        // sr=0 (unknown rate): return mono as-is instead of diverging
        // ([0.5,-0.5] frames to 0.0; trailing unpaired sample dropped)
        let out = to_target_mono(&[0.5, -0.5, 0.5], 2, 0);
        assert_eq!(out, vec![0.0]);
        // channels=0: passthrough as mono, no chunks_exact(0) panic
        let out = to_target_mono(&[0.25, 0.75], 0, 16_000);
        assert_eq!(out, vec![0.25, 0.75]);
        // 空输入
        assert!(to_target_mono(&[], 2, 48_000).is_empty());
    }
}
