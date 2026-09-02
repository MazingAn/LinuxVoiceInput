//! 定位：引擎与热词通道的验证 CLI（非产品路径）。
//!
//! 功能：对 wav 跑 SenseVoice / Qwen3 识别，输出加载/推理延迟与 RTF；
//! 验证嵌入式热词偏置通道。
//!
//! 设计原则：最小实现直接压在 sherpa-onnx 上，验证结论反哺引擎 crate。
//!
//! 用法：lvi-spike [--engine sensevoice|qwen3] [--hotwords 词1,词2] <wav>

use std::time::Instant;

#[derive(Default)]
struct Args {
    engine: String,
    provider: String,
    hotwords: Option<String>,
    wav: String,
    sensevoice_dir: String,
    qwen3_dir: String,
}

fn parse_args() -> Args {
    let mut a = Args {
        engine: "sensevoice".into(),
        provider: "cpu".into(),
        sensevoice_dir: format!(
            "{}/models/linux-voice-input/sensevoice-small/2024-07-17",
            std::env::var("HOME").unwrap()
        ),
        qwen3_dir: format!(
            "{}/models/linux-voice-input/qwen3-asr-0.6b",
            std::env::var("HOME").unwrap()
        ),
        ..Default::default()
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--engine" => a.engine = it.next().unwrap_or_default(),
            "--provider" => a.provider = it.next().unwrap_or_default(),
            "--hotwords" => a.hotwords = Some(it.next().unwrap_or_default()),
            "--sensevoice-dir" => a.sensevoice_dir = it.next().unwrap_or_default(),
            "--qwen3-dir" => a.qwen3_dir = it.next().unwrap_or_default(),
            _ => a.wav = arg,
        }
    }
    a
}

fn main() {
    let args = parse_args();
    let wave = sherpa_onnx::Wave::read(&args.wav).expect("failed to read wav");
    let duration = wave.samples().len() as f64 / wave.sample_rate() as f64;
    println!(
        "engine={} duration {duration:.2}s sample_rate {}",
        args.engine,
        wave.sample_rate()
    );

    let mut config = sherpa_onnx::OfflineRecognizerConfig::default();
    config.model_config.provider = Some(args.provider.clone());
    config.model_config.num_threads = 4;

    match args.engine.as_str() {
        "sensevoice" => {
            config.model_config.sense_voice = sherpa_onnx::OfflineSenseVoiceModelConfig {
                model: Some(format!("{}/model.int8.onnx", args.sensevoice_dir)),
                language: Some("auto".to_string()),
                use_itn: true,
            };
            config.model_config.tokens = Some(format!("{}/tokens.txt", args.sensevoice_dir));
        }
        "qwen3" => {
            config.model_config.qwen3_asr = sherpa_onnx::OfflineQwen3ASRModelConfig {
                conv_frontend: Some(format!("{}/conv_frontend.onnx", args.qwen3_dir)),
                encoder: Some(format!("{}/encoder.int8.onnx", args.qwen3_dir)),
                decoder: Some(format!("{}/decoder.int8.onnx", args.qwen3_dir)),
                tokenizer: Some(format!("{}/tokenizer", args.qwen3_dir)),
                hotwords: args.hotwords.clone(),
                ..Default::default()
            };
        }
        other => panic!("unknown engine: {other} (sensevoice | qwen3)"),
    }

    let t0 = Instant::now();
    let recognizer =
        sherpa_onnx::OfflineRecognizer::create(&config).expect("failed to create recognizer");
    let load = t0.elapsed().as_secs_f64();

    let t1 = Instant::now();
    let stream = recognizer.create_stream();
    stream.accept_waveform(wave.sample_rate(), wave.samples());
    recognizer.decode(&stream);
    let infer = t1.elapsed().as_secs_f64();

    let text = stream.get_result().map(|r| r.text).unwrap_or_default();
    if let Some(hw) = &args.hotwords {
        println!("hotwords: {hw}");
    }
    println!("transcript: {text}");
    println!(
        "load {load:.3}s | infer {infer:.3}s | RTF {:.3}",
        infer / duration
    );
}
