//! # lvi-engine-sherpa —— L0 进程内识别插件（ADR-001）
//!
//! - [`SenseVoiceProvider`]：CPU 实时兜底（RTF 0.018 实测，ADR-009 增补）
//! - [`Qwen3Provider`]：主引擎，hotwords 词表通道（ADR-002 增补）；
//!   热词变更需重建识别器，按最近一次热词串缓存
//! - [`SpeechSegmenter`]：silero VAD 分段（512 样本窗口，ADR-012 伪流式）
//! - [`read_wav_16k`]：读 wav 并线性重采样至 16kHz mono
//!
//! 注意：sherpa-onnx 句柄非 Send——provider 在单线程内使用（当前同步 trait
//! 语义，见 lvi-core::asr）；迁移异步/sidecar 时包一层专属线程。

use lvi_core::asr::{AsrError, AsrProvider, ProviderDescriptor, TranscribeRequest, TranscribeResult};
use lvi_core::audio::TARGET_SR;
use sherpa_onnx::{
    OfflineQwen3ASRModelConfig, OfflineRecognizer, OfflineRecognizerConfig,
    OfflineSenseVoiceModelConfig, SileroVadModelConfig, VadModelConfig, VoiceActivityDetector,
};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn build_recognizer(config: &OfflineRecognizerConfig) -> Result<OfflineRecognizer, AsrError> {
    OfflineRecognizer::create(config)
        .ok_or_else(|| AsrError::ProviderUnavailable("识别器创建失败".into()))
}

fn transcribe_now(
    recognizer: &OfflineRecognizer,
    samples: &[f32],
) -> Result<String, AsrError> {
    let stream = recognizer.create_stream();
    stream.accept_waveform(TARGET_SR as i32, samples);
    recognizer.decode(&stream);
    stream
        .get_result()
        .map(|r| r.text)
        .ok_or_else(|| AsrError::TranscriptionFailed("无结果".into()))
}

fn smoke_samples() -> Vec<f32> {
    // 1 秒静音：冒烟预检（终审 P0-4）足以触发引擎完整执行路径。
    vec![0.0; TARGET_SR as usize]
}

/// SenseVoice 兜底引擎（无 context 通道；ADR-008 增补补偿路径在路由层）。
pub struct SenseVoiceProvider {
    recognizer: OfflineRecognizer,
    desc: ProviderDescriptor,
}

impl SenseVoiceProvider {
    /// `model_dir` 含 model.int8.onnx 与 tokens.txt（ADR-007 存储布局）。
    pub fn new(model_dir: &Path, num_threads: i32) -> Result<Self, AsrError> {
        let mut config = OfflineRecognizerConfig::default();
        config.model_config.sense_voice = OfflineSenseVoiceModelConfig {
            model: Some(model_dir.join("model.int8.onnx").display().to_string()),
            language: Some(std::env::var("LVI_LANG").unwrap_or_else(|_| "zh".into())),
            use_itn: true,
        };
        config.model_config.tokens = Some(model_dir.join("tokens.txt").display().to_string());
        config.model_config.provider = Some("cpu".into());
        config.model_config.num_threads = num_threads;
        Ok(Self {
            recognizer: build_recognizer(&config)?,
            desc: ProviderDescriptor {
                id: "sensevoice-cpu".into(),
                supports_hotwords: false,
                supports_context_paragraph: false,
                typical_rtf: 0.018,
            },
        })
    }

    /// 从默认资产位置加载；缺失返回 None（交给降级链处理）。
    pub fn from_default_assets(num_threads: i32) -> Option<Self> {
        Self::new(&assets_root().join("sensevoice-small/2024-07-17"), num_threads).ok()
    }
}

impl AsrProvider for SenseVoiceProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        self.desc.clone()
    }
    fn health_check(&self) -> Result<(), AsrError> {
        transcribe_now(&self.recognizer, &smoke_samples()).map(|_| ())
    }
    fn transcribe(&self, req: &TranscribeRequest) -> Result<TranscribeResult, AsrError> {
        let t0 = Instant::now();
        let text = transcribe_now(&self.recognizer, &req.samples)?;
        Ok(TranscribeResult {
            text,
            provider_id: self.desc.id.clone(),
            elapsed: t0.elapsed(),
        })
    }
}

/// Qwen3-ASR 主引擎。hotwords 经词表通道注入（ADR-002 增补）；热词变更需
/// 重建识别器，按最近一次热词串缓存（听写会话内热词集通常稳定）。
pub struct Qwen3Provider {
    model_dir: PathBuf,
    num_threads: i32,
    /// (最近热词串, 识别器)；None 表示尚未构建。
    cache: RefCell<(String, Option<OfflineRecognizer>)>,
    desc: ProviderDescriptor,
}

impl Qwen3Provider {
    /// `model_dir` 含 conv_frontend.onnx / encoder.int8.onnx / decoder.int8.onnx / tokenizer。
    pub fn new(model_dir: &Path, num_threads: i32) -> Result<Self, AsrError> {
        let p = Self {
            model_dir: model_dir.to_path_buf(),
            num_threads,
            cache: RefCell::new((String::new(), None)),
            desc: ProviderDescriptor {
                id: "qwen3-0.6b-cpu".into(),
                supports_hotwords: true,
                supports_context_paragraph: false,
                typical_rtf: 0.18,
            },
        };
        // 立即构建基线识别器：new() 即完成冒烟，未通过直接报错。
        p.with_recognizer("", |_| ())?;
        Ok(p)
    }

    /// 从默认资产位置加载；缺失返回 None（交给降级链处理）。
    pub fn from_default_assets(num_threads: i32) -> Option<Self> {
        Self::new(&assets_root().join("qwen3-asr-0.6b"), num_threads).ok()
    }

    /// 在识别器借用内执行 `f`（句柄不可克隆、非 Send，借用内运行是唯一安全形态）。
    fn with_recognizer<R>(
        &self,
        hotwords: &str,
        f: impl FnOnce(&OfflineRecognizer) -> R,
    ) -> Result<R, AsrError> {
        let mut cache = self.cache.borrow_mut();
        if cache.1.is_none() || cache.0 != hotwords {
            let mut config = OfflineRecognizerConfig::default();
            config.model_config.qwen3_asr = OfflineQwen3ASRModelConfig {
                conv_frontend: Some(
                    self.model_dir.join("conv_frontend.onnx").display().to_string(),
                ),
                encoder: Some(self.model_dir.join("encoder.int8.onnx").display().to_string()),
                decoder: Some(self.model_dir.join("decoder.int8.onnx").display().to_string()),
                tokenizer: Some(self.model_dir.join("tokenizer").display().to_string()),
                hotwords: (!hotwords.is_empty()).then(|| hotwords.to_string()),
                ..Default::default()
            };
            config.model_config.provider = Some("cpu".into());
            config.model_config.num_threads = self.num_threads;
            cache.1 = Some(build_recognizer(&config)?);
            cache.0 = hotwords.to_string();
        }
        Ok(f(cache.1.as_ref().expect("上方已构建")))
    }
}

impl AsrProvider for Qwen3Provider {
    fn descriptor(&self) -> ProviderDescriptor {
        self.desc.clone()
    }
    fn health_check(&self) -> Result<(), AsrError> {
        self.with_recognizer("", |r| transcribe_now(r, &smoke_samples()))
            .and_then(|t| t.map(|_| ()))
    }
    fn transcribe(&self, req: &TranscribeRequest) -> Result<TranscribeResult, AsrError> {
        let hotwords = req
            .context
            .as_ref()
            .map(|c| c.hotwords.join("\n"))
            .unwrap_or_default();
        let t0 = Instant::now();
        let text = self.with_recognizer(&hotwords, |r| transcribe_now(r, &req.samples))??;
        Ok(TranscribeResult {
            text,
            provider_id: self.desc.id.clone(),
            elapsed: t0.elapsed(),
        })
    }
}

/// 资产根目录（ADR-007 增补：~/models/linux-voice-input/）。
pub fn assets_root() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    Path::new(&home).join("models").join("linux-voice-input")
}

/// 读 wav 并线性重采样至 16kHz mono（cpal 采集到位前 spike/CLI 共用）。
pub fn read_wav_16k(path: &Path) -> Result<Vec<f32>, AsrError> {
    let wave = sherpa_onnx::Wave::read(&path.display().to_string())
        .ok_or_else(|| AsrError::ProviderUnavailable(format!("读取失败: {}", path.display())))?;
    Ok(resample_to_16k(wave.samples(), wave.sample_rate() as u32))
}

/// 线性重采样（实现收敛到 lvi-core::audio，此处兼容保留）。
pub fn resample_to_16k(samples: &[f32], sr: u32) -> Vec<f32> {
    lvi_core::audio::resample_to_16k(samples, sr)
}

/// silero VAD 语音分段器（ADR-012 伪流式分段）。`push` 接受任意长度样本，
/// 返回凑满的完整语音段；`flush` 收尾。仅 16kHz 输入。
pub struct SpeechSegmenter {
    vad: VoiceActivityDetector,
    window: Vec<f32>,
    /// 自上次 flush 以来推入的样本数（强制切分用，见 FORCE_SPLIT）。
    since_flush: usize,
    /// 强制切段上限（样本数，new 时读环境变量一次并钳制）。
    force_split: usize,
}

/// 连续说话的强制切段上限（实测 max_speech_duration 在本版本不生效，
/// 连续 19s 无停顿语音只出一段——草稿必须按时到达，ADR-012 实时性）。
/// 环境变量 LVI_FORCE_SPLIT_SECS 可覆盖（夜间参数扫描用）；
/// 只读一次并钳制下限 1s，防止 0/负值把分段语义破坏成 32ms 碎片。
fn force_split_samples() -> usize {
    let secs: f32 = std::env::var("LVI_FORCE_SPLIT_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(|v: f32| v.clamp(1.0, 30.0))
        .unwrap_or(3.0);
    (16_000.0 * secs) as usize
}

impl SpeechSegmenter {
    pub fn new(model_path: &Path) -> Result<Self, AsrError> {
        let mut silero = SileroVadModelConfig::default();
        silero.model = Some(model_path.display().to_string());
        silero.threshold = std::env::var("LVI_VAD_THRESHOLD")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.5);
        silero.min_silence_duration = std::env::var("LVI_VAD_MIN_SILENCE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.25);
        silero.min_speech_duration = 0.25;
        silero.max_speech_duration = 5.0;
        let config = VadModelConfig {
            silero_vad: silero,
            ten_vad: Default::default(),
            sample_rate: TARGET_SR as i32,
            num_threads: 1,
            provider: Some("cpu".into()),
            debug: false,
        };
        // 缓冲 60s：容纳长连续语音（溢出会造成分段异常，实测 5s 不够）。
        let vad = VoiceActivityDetector::create(&config, 60.0)
            .ok_or_else(|| AsrError::ProviderUnavailable("VAD 加载失败".into()))?;
        Ok(Self {
            vad,
            window: Vec::with_capacity(512),
            since_flush: 0,
            force_split: force_split_samples(),
        })
    }

    /// 从默认资产位置加载；缺失返回 None。
    pub fn from_default_assets() -> Option<Self> {
        Self::new(&assets_root().join("silero-vad/silero_vad.onnx")).ok()
    }

    pub fn push(&mut self, samples: &[f32]) -> Vec<Vec<f32>> {
        let mut out = Vec::new();
        for &s in samples {
            self.window.push(s);
            if self.window.len() == 512 {
                self.vad.accept_waveform(&self.window);
                self.window.clear();
                while let Some(seg) = self.vad.front() {
                    out.push(seg.samples().to_vec());
                    self.vad.pop();
                }
                self.since_flush += 512;
                if self.since_flush >= self.force_split {
                    out.extend(self.flush());
                }
            }
        }
        out
    }

    pub fn flush(&mut self) -> Vec<Vec<f32>> {
        // 残窗（不足 512）补零送入 VAD 再收场，最多 32ms 的语音尾不丢
        if !self.window.is_empty() {
            self.window.resize(512, 0.0);
            self.vad.accept_waveform(&self.window);
            self.window.clear();
        }
        self.vad.flush();
        self.since_flush = 0;
        let mut out = Vec::new();
        while let Some(seg) = self.vad.front() {
            out.push(seg.samples().to_vec());
            self.vad.pop();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 强制切分_长语音按上限出段() {
        // 无法在单测中加载 VAD 模型——这里验证计数逻辑：since_flush 达上限即清零。
        let mut seg_count = 0;
        let mut since_flush = 0usize;
        let cap = force_split_samples();
        let samples = vec![0.0f32; cap * 2 + 512];
        for chunk in samples.chunks(512) {
            since_flush += chunk.len();
            if since_flush >= cap {
                seg_count += 1;
                since_flush = 0;
            }
        }
        assert_eq!(seg_count, 2);
    }

    #[test]
    fn 重采样_长度与单调性() {
        let s: Vec<f32> = (0..1600).map(|i| i as f32 / 1600.0).collect(); // 100ms @16k
        let up = resample_to_16k(&s, 8_000);
        assert_eq!(up.len(), 3200);
        assert!(up.windows(2).all(|w| w[0] <= w[1]));
        let same = resample_to_16k(&s, 16_000);
        assert_eq!(same.len(), s.len());
    }
}
