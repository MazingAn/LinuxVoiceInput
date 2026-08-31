//! 第 0 步 CPU spike（README 实施路线）：sherpa-onnx 加载 SenseVoice int8 模型，
//! 对 wav 文件做中文识别，输出创建/识别耗时与 RTF，验证 ADR-009 路由器的引擎底座。
//!
//! 用法：cargo run -p lvi-spike --release -- <wav> [模型目录]
//! 模型目录默认 ~/models/linux-voice-input/sensevoice-small/2024-07-17（ADR-007 存储布局）。

use std::time::Instant;

fn main() {
    let mut args = std::env::args().skip(1);
    let wav_path = args
        .next()
        .expect("用法: lvi-spike <wav> [模型目录]");
    let model_dir = args
        .next()
        .unwrap_or_else(|| {
            format!("{}/models/linux-voice-input/sensevoice-small/2024-07-17", std::env::var("HOME").unwrap())
        });

    let wave = sherpa_onnx::Wave::read(&wav_path).expect("读取 wav 失败");
    let duration = wave.samples().len() as f64 / wave.sample_rate() as f64;
    println!("音频: {wav_path}  时长 {duration:.2}s  采样率 {}", wave.sample_rate());

    let mut config = sherpa_onnx::OfflineRecognizerConfig::default();
    config.model_config.sense_voice = sherpa_onnx::OfflineSenseVoiceModelConfig {
        model: Some(format!("{model_dir}/model.int8.onnx")),
        language: Some("auto".to_string()),
        use_itn: true,
    };
    config.model_config.tokens = Some(format!("{model_dir}/tokens.txt"));
    config.model_config.provider = Some("cpu".to_string());
    config.model_config.num_threads = 4;

    let t0 = Instant::now();
    let recognizer =
        sherpa_onnx::OfflineRecognizer::create(&config).expect("创建识别器失败");
    let load = t0.elapsed().as_secs_f64();

    let t1 = Instant::now();
    let stream = recognizer.create_stream();
    stream.accept_waveform(wave.sample_rate(), wave.samples());
    recognizer.decode(&stream);
    let infer = t1.elapsed().as_secs_f64();

    let text = stream.get_result().map(|r| r.text).unwrap_or_default();
    println!("识别结果: {text}");
    println!("加载 {load:.3}s | 识别 {infer:.3}s | RTF {infer:.3}");
}
