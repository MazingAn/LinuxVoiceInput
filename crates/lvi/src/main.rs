//! # lvi —— CLI 应用壳
//!
//! 定位：参数解析与组装，逻辑全部在 lvi-core 与适配 crate。
//!
//! 功能：`daemon` 常驻服务（主形态）、`live` 过渡听写、`mic-test`
//! 采集诊断、`dictate` 离线听写演示。
//!
//! 设计原则：薄壳——壳内不出现业务逻辑。

use lvi_core::asr::{AsrProvider, AsrRouter, TranscribeRequest};
use serde::Deserialize;
use lvi_core::session::{Command, InputEvent, Mode, SessionMachine, SessionState};
use lvi_engine_sherpa::{read_wav_16k, Qwen3Provider, SenseVoiceProvider, SpeechSegmenter};
use std::path::PathBuf;
use std::time::Instant;

mod live;
mod serve;

/// 全局热键默认组合（可用 config.toml 的 hotkey 覆盖，CLI --hotkey 优先级最高）。
const DEFAULT_HOTKEY: &str = "ctrl+alt+space";

#[derive(Deserialize)]
struct AppConfig {
    hotkey: Option<String>,
}

/// 热键解析顺序：CLI 参数 > config.toml > 默认值。
fn resolve_hotkey(cli: Option<String>) -> String {
    if cli.is_some() {
        return cli.unwrap();
    }
    let path = std::env::var("HOME")
        .map(|h| std::path::PathBuf::from(h).join(".config/linux-voice-input/config.toml"))
        .unwrap_or_default();
    if let Ok(text) = std::fs::read_to_string(&path) {
        match toml::from_str::<AppConfig>(&text) {
            Ok(c) => {
                if let Some(hk) = c.hotkey {
                    return hk;
                }
            }
            Err(e) => eprintln!("warning: bad config.toml ({}), ignored: {e}", path.display()),
        }
    }
    DEFAULT_HOTKEY.to_string()
}

fn main() {
    let mut it = std::env::args().skip(1);
    match it.next().as_deref() {
        None | Some("-h") | Some("--help") | Some("help") => {
            print_usage(None);
        }
        Some("serve") => {
            let mut engine = "qwen3".to_string();
            let mut gui = true;
            let mut hotwords: Option<String> = None;
            let mut hotkey: Option<String> = None;
            while let Some(x) = it.next() {
                match x.as_str() {
                    "--engine" => engine = it.next().unwrap_or_else(|| engine.clone()),
                    "--no-gui" => gui = false,
                    "--hotwords" => hotwords = it.next(),
                    "--hotkey" => hotkey = it.next(),
                    other => { eprintln!("serve: unknown argument {other}"); std::process::exit(2); }
                }
            }
            let hotkey = resolve_hotkey(hotkey);
            if let Err(e) = serve::run(&engine, gui, hotwords, &hotkey) {
                eprintln!("serve: {e}");
                std::process::exit(1);
            }
        }
        Some("live") => {
            let mut engine = "qwen3".to_string();
            let mut inject = true;
            let mut gui = true;
            let mut hotwords: Option<String> = None;
            let mut hotkey: Option<String> = None;
            let mut rest: Vec<String> = Vec::new();
            let mut a = it;
            while let Some(x) = a.next() {
                match x.as_str() {
                    "--engine" => engine = a.next().unwrap_or_else(|| engine.clone()),
                    "--no-inject" => inject = false,
                    "--no-gui" => gui = false,
                    "--hotwords" => hotwords = a.next(),
                    "--hotkey" => hotkey = a.next(),
                    other => rest.push(other.to_string()),
                }
            }
            if !rest.is_empty() {
                eprintln!("live: unknown arguments {rest:?}");
                std::process::exit(2);
            }
            let hotkey = resolve_hotkey(hotkey);
            if let Err(e) = live::run(&engine, inject, gui, hotwords, &hotkey) {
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
            print_usage(other);
            if other.is_some() {
                eprintln!("unknown subcommand: {other:?}");
                std::process::exit(2);
            }
        }
    }
}

fn print_usage(other: Option<&str>) {
    let usage = "lvi {ver} — usage:\n  lvi serve [--engine qwen3|sensevoice] [--hotkey combo] [--no-gui] [--hotwords w1,w2]  # resident service (with the IBus engine)\n  lvi live [--engine qwen3|sensevoice] [--hotkey combo] [--no-inject] [--no-gui] [--hotwords w1,w2]\n  lvi mic-test\n  lvi dictate [--engine qwen3|sensevoice] [--no-vad] <wav>";
    println!("{}", usage.replace("{ver}", env!("CARGO_PKG_VERSION")));
    let _ = other;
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
        eprintln!("dictate: wav path required");
        std::process::exit(2);
    };

    // fallback chain: primary engine first, fallback after, missing skipped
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
            eprintln!("unknown engine: {other}");
            std::process::exit(2);
        }
    }
    if providers.is_empty() {
        eprintln!("no ASR engine available; place models under ~/models/linux-voice-input/");
        std::process::exit(1);
    }
    let router = AsrRouter::new(providers);

    println!("== smoke probe ==");
    for (id, r) in router.preflight() {
        println!("  {id}: {}", r.is_ok().then(|| "OK").unwrap_or("FAIL"));
    }

    // state machine: commands "executed" here (headless print = injection)
    let mut machine = SessionMachine::new(Mode::Toggle);
    let execute = |cmds: &[Command], draft_len: &mut usize| {
        for c in cmds {
            match c {
                Command::StartCapture => println!("[state] start capture (streaming drafts)"),
                Command::StopCapture => println!("[state] stop capture"),
                Command::AppendDraft { text } => {
                    *draft_len += text.chars().count();
                    println!("  draft+ {text}");
                }
                Command::ClearDraft { draft } => {
                    *draft_len = 0;
                    println!("[inject] backspace x{} clears draft \"{draft}\"", draft.chars().count())
                }
                Command::RunOptimization => {
                    println!("[state] submitted (Enter) -> full re-recognition + context + polish")
                }
                Command::ReplaceDraft { draft, final_text } => {
                    println!(
                        "[inject] backspace x{} + replace with \"{final_text}\" (edit distance {})",
                        draft.chars().count(),
                        edit_distance(draft, final_text)
                    );
                    *draft_len = 0;
                }
            }
        }
    };

    let mut draft_len = 0usize;
    println!("\n== hotkey down ==");
    execute(&machine.step(InputEvent::HotkeyDown), &mut draft_len);

    // ---- 伪流式：VAD 分段 → 逐段识别 → 草稿上屏 ----
    let samples = read_wav_16k(&PathBuf::from(&wav)).expect("failed to read wav");
    let total = samples.len() as f64 / 16_000.0;
    println!("audio {wav} duration {total:.2}s (16kHz mono)");

    let segments: Vec<Vec<f32>> = if use_vad {
        let mut seg = SpeechSegmenter::from_default_assets().expect("silero VAD missing (~/models/linux-voice-input/silero-vad/)");
        let mut all = seg.push(&samples);
        all.extend(seg.flush());
        all
    } else {
        vec![samples.clone()]
    };
    println!("VAD segments: {}\n", segments.len());

    for (i, seg) in segments.iter().enumerate() {
        let _t0 = Instant::now();
        let r = router
            .transcribe(&TranscribeRequest { samples: seg.clone(), context: None })
            .expect("transcribe failed (fallback chain exhausted)");
        println!(
            "segment {}/{} ({:.2}s) in {:?} -> \"{}\"",
            i + 1,
            segments.len(),
            seg.len() as f64 / 16_000.0,
            r.elapsed,
            r.text
        );
        execute(&machine.step(InputEvent::PartialText { text: r.text }), &mut draft_len);
    }
    assert!(matches!(machine.state(), SessionState::Recording { .. }));

    // Enter -> full optimization (re-recognize whole audio, no hotwords)
    println!("\n== Enter: commit ==");
    execute(&machine.step(InputEvent::Commit), &mut draft_len);
    let t0 = Instant::now();
    let full = router
        .transcribe(&TranscribeRequest { samples, context: None })
        .expect("final transcribe failed");
    println!("final optimization ({:?}) -> \"{}\"", t0.elapsed(), full.text);
    execute(
        &machine.step(InputEvent::FinalText { text: full.text }),
        &mut draft_len,
    );
    assert_eq!(*machine.state(), SessionState::Idle);
    println!("\n== done: Idle, draft replaced ==");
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
