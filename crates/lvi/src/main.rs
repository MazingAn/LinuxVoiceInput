//! # lvi —— 应用壳（ADR-001）
//!
//! 薄壳：组装 lvi-core 与平台/引擎实现。当前子命令：
//! - `dictate`：headless 伪流式听写演示（ADR-012 全流程：分段→草稿→提交→
//!   整体优化→替换），用于无 GUI 增量的端到端验证
//! - 麦克风采集/热键/悬浮窗/托盘：待系统依赖与后续增量（见 README 实施路线）

use lvi_core::asr::{AsrProvider, AsrRouter, TranscribeRequest};
use lvi_core::session::{Command, InputEvent, Mode, SessionMachine, SessionState};
use lvi_engine_sherpa::{read_wav_16k, Qwen3Provider, SenseVoiceProvider, SpeechSegmenter};
use std::path::PathBuf;
use std::time::Instant;

mod daemon;
mod live;

fn main() {
    let mut it = std::env::args().skip(1);
    match it.next().as_deref() {
        Some("daemon") => {
            let mut engine = "qwen3".to_string();
            let mut gui = true;
            let mut hotwords: Option<String> = None;
            while let Some(x) = it.next() {
                match x.as_str() {
                    "--engine" => engine = it.next().unwrap_or_else(|| engine.clone()),
                    "--no-gui" => gui = false,
                    "--hotwords" => hotwords = it.next(),
                    other => { eprintln!("daemon: 未知参数 {other}"); std::process::exit(2); }
                }
            }
            if let Err(e) = daemon::run(&engine, gui, hotwords) {
                eprintln!("daemon: {e}");
                std::process::exit(1);
            }
        }
        Some("live") => {
            let mut engine = "qwen3".to_string();
            let mut inject = true;
            let mut gui = true;
            let mut hotwords: Option<String> = None;
            let mut rest: Vec<String> = Vec::new();
            let mut a = it;
            while let Some(x) = a.next() {
                match x.as_str() {
                    "--engine" => engine = a.next().unwrap_or_else(|| engine.clone()),
                    "--no-inject" => inject = false,
                    "--no-gui" => gui = false,
                    "--hotwords" => hotwords = a.next(),
                    other => rest.push(other.to_string()),
                }
            }
            if !rest.is_empty() {
                eprintln!("live: 未知参数 {rest:?}");
                std::process::exit(2);
            }
            if let Err(e) = live::run(&engine, inject, gui, hotwords) {
                eprintln!("live: {e}");
                std::process::exit(1);
            }
        }
        Some("mic-test") => {
            if let Err(e) = live::mic_test() {
                eprintln!("mic-test: {e}");
                std::process::exit(1);
            }
        }
        Some("dictate") => dictate(it.collect()),
        other => {
            println!(
                "lvi {} — 用法:\n  lvi daemon [--engine qwen3|sensevoice] [--no-gui] [--hotwords 词1,词2]  # 常驻服务（配合 IBus 引擎）\n  lvi live [--engine qwen3|sensevoice] [--no-inject] [--no-gui] [--hotwords 词1,词2]\n  lvi mic-test\n  lvi dictate [--engine qwen3|sensevoice] [--no-vad] <wav>",
                env!("CARGO_PKG_VERSION")
            );
            if other.is_some() {
                eprintln!("未知子命令: {other:?}");
                std::process::exit(2);
            }
        }
    }
}

fn dictate(args: Vec<String>) {
    let mut engine = "qwen3".to_string();
    let mut use_vad = true;
    let mut wav: Option<String> = None;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--engine" => engine = it.next().unwrap_or_else(|| engine.clone()),
            "--no-vad" => use_vad = false,
            other => wav = Some(other.to_string()),
        }
    }
    let Some(wav) = wav else {
        eprintln!("dictate: 需要 wav 路径");
        std::process::exit(2);
    };

    // ---- 降级链组装（ADR-009）：主引擎在前，兜底在后，缺失自动跳过 ----
    let mut providers: Vec<Box<dyn AsrProvider>> = Vec::new();
    match engine.as_str() {
        "qwen3" => {
            if let Some(p) = Qwen3Provider::from_default_assets(4) {
                providers.push(Box::new(p));
            }
            if let Some(p) = SenseVoiceProvider::from_default_assets(4) {
                providers.push(Box::new(p));
            }
        }
        "sensevoice" => {
            if let Some(p) = SenseVoiceProvider::from_default_assets(4) {
                providers.push(Box::new(p));
            }
        }
        other => {
            eprintln!("未知引擎: {other}");
            std::process::exit(2);
        }
    }
    if providers.is_empty() {
        eprintln!("无可用引擎：请先按 ADR-007 布局放置模型到 ~/models/linux-voice-input/");
        std::process::exit(1);
    }
    let router = AsrRouter::new(providers);

    println!("== 冒烟预检（ADR-009 终审 P0-4）==");
    for (id, r) in router.preflight() {
        println!("  {id}: {}", r.is_ok().then(|| "OK").unwrap_or("FAIL"));
    }

    // ---- 状态机（ADR-004/005/012）：命令在这里被"执行"（headless 打印即注入）----
    let mut machine = SessionMachine::new(Mode::Toggle);
    let execute = |cmds: &[Command], draft_len: &mut usize| {
        for c in cmds {
            match c {
                Command::StartCapture => println!("[状态] 开始录音（流式草稿上屏）"),
                Command::StopCapture => println!("[状态] 停止采集"),
                Command::AppendDraft { text } => {
                    *draft_len += text.chars().count();
                    println!("  草稿+ {text}");
                }
                Command::ClearDraft { draft } => {
                    *draft_len = 0;
                    println!("[注入] 退格×{} 清除草稿「{draft}」", draft.chars().count())
                }
                Command::RunOptimization => {
                    println!("[状态] 已提交（回车）→ 整体优化：全音频重识别 + 上下文 + 纠错")
                }
                Command::ReplaceDraft { draft, final_text } => {
                    println!(
                        "[注入] 退格×{} + 替换为「{final_text}」（编辑距离 {}）",
                        draft.chars().count(),
                        edit_distance(draft, final_text)
                    );
                    *draft_len = 0;
                }
            }
        }
    };

    let mut draft_len = 0usize;
    println!("\n== 热键按下 ==");
    execute(&machine.step(InputEvent::HotkeyDown), &mut draft_len);

    // ---- 伪流式：VAD 分段 → 逐段识别 → 草稿上屏 ----
    let samples = read_wav_16k(&PathBuf::from(&wav)).expect("读 wav 失败");
    let total = samples.len() as f64 / 16_000.0;
    println!("音频 {wav} 时长 {total:.2}s（16kHz mono）");

    let segments: Vec<Vec<f32>> = if use_vad {
        let mut seg = SpeechSegmenter::from_default_assets().expect("silero VAD 缺失（~/models/linux-voice-input/silero-vad/）");
        let mut all = seg.push(&samples);
        all.extend(seg.flush());
        all
    } else {
        vec![samples.clone()]
    };
    println!("VAD 分段数: {}\n", segments.len());

    for (i, seg) in segments.iter().enumerate() {
        let _t0 = Instant::now();
        let r = router
            .transcribe(&TranscribeRequest { samples: seg.clone(), context: None })
            .expect("识别失败（降级链耗尽）");
        println!(
            "段{}/{}（{:.2}s）识别 {:?} → 「{}」",
            i + 1,
            segments.len(),
            seg.len() as f64 / 16_000.0,
            r.elapsed,
            r.text
        );
        execute(&machine.step(InputEvent::PartialText { text: r.text }), &mut draft_len);
    }
    assert!(matches!(machine.state(), SessionState::Recording { .. }));

    // ---- 回车提交 → 整体优化（对整轮音频重识别，词表热词暂空）----
    println!("\n== 回车提交 ==");
    execute(&machine.step(InputEvent::Commit), &mut draft_len);
    let t0 = Instant::now();
    let full = router
        .transcribe(&TranscribeRequest { samples, context: None })
        .expect("优化识别失败");
    println!("整体优化（{:?}）→ 「{}」", t0.elapsed(), full.text);
    execute(
        &machine.step(InputEvent::FinalText { text: full.text }),
        &mut draft_len,
    );
    assert_eq!(*machine.state(), SessionState::Idle);
    println!("\n== 完成：Idle，草稿已替换 ==");
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut dp = vec![vec![0; b.len() + 1]; a.len() + 1];
    for (i, row) in dp.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=b.len() {
        dp[0][j] = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            dp[i][j] = (dp[i - 1][j] + 1)
                .min(dp[i][j - 1] + 1)
                .min(dp[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]));
        }
    }
    dp[a.len()][b.len()]
}
