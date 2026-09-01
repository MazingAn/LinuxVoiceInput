//! `lvi daemon`：常驻语音输入服务（Roadmap M1，ADR-013）。
//!
//! 连续会话语义（输入法形态）：启用期间持续监听——
//! - 语音段 → 草稿引擎 → **Partial** 事件（IBus 引擎转 preedit，光标处内联）
//! - 静默 ≥ LVI_FINAL_SILENCE（默认 0.7s）→ 终稿引擎（热词+后处理+防幻觉）→
//!   **Final** 事件（IBus 引擎 commit 上屏）→ 清空累计，继续监听
//! - 药丸 UI 保留为状态指示；文本经 IBus 框架交付，不再注入
//!
//! 控制接口：UDS/JSON（`$XDG_RUNTIME_DIR/lvi-input.sock`），DBus 二期。
//! 热键 Ctrl+Alt+Space：切换 ibus 引擎 `lvi` ↔ 原输入源。

use crate::live::{make_mic, AsyncEngine, Phase, UiState};
use lvi_core::asr::ContextHint;
use lvi_core::post;
use lvi_engine_sherpa::SpeechSegmenter;
use std::io::Write;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub fn run(engine: &str, gui: bool, hotwords_cli: Option<String>) -> Result<(), String> {
    let state = Arc::new(Mutex::new(UiState {
        phase: Phase::Idle,
        hint: "语音输入就绪".into(),
        ..Default::default()
    }));
    let (err_tx, err_rx) = std::sync::mpsc::channel::<String>();
    let engine_owned = engine.to_string();
    let st = Arc::clone(&state);

    let coord = std::thread::Builder::new()
        .name("lvi-coord".into())
        .spawn(move || {
            if let Err(e) = coordinate(&engine_owned, hotwords_cli, st) {
                let _ = err_tx.send(e);
            }
        })
        .map_err(|e| format!("线程创建失败: {e}"))?;

    if gui {
        let gui_err = crate::gui::run_overlay(Arc::clone(&state), dummy_cmd_tx());
        let _ = coord.join();
        match gui_err {
            Ok(()) => err_rx.try_recv().map(Err).unwrap_or(Ok(())),
            e => e,
        }
    } else {
        coord.join().map_err(|_| "协调线程崩溃".to_string())?;
        err_rx.try_recv().map(Err).unwrap_or(Ok(()))
    }
}

fn dummy_cmd_tx() -> crossbeam_channel::Sender<crate::live::UiCmd> {
    let (tx, _rx) = crossbeam_channel::bounded::<crate::live::UiCmd>(1);
    tx
}

// ---------------------------------------------------------------------------
// UDS/JSON 控制接口：事件下行（daemon → IBus 引擎）
// ---------------------------------------------------------------------------

fn socket_path() -> PathBuf {
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(runtime).join("lvi-input.sock")
}

fn emit_event(streams: &Mutex<Vec<UnixStream>>, event: &str, text: &str) {
    let line = format!("{{\"type\":\"{event}\",\"text\":{}}}\n", json_string(text));
    let mut ss = streams.lock().expect("streams");
    ss.retain_mut(|s| s.write_all(line.as_bytes()).is_ok());
}

/// 最小 JSON 字符串转义
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn serve_socket(streams: Arc<Mutex<Vec<UnixStream>>>) -> Result<(), String> {
    let path = socket_path();
    let _ = std::fs::remove_file(&path);
    let listener =
        UnixListener::bind(&path).map_err(|e| format!("控制接口监听失败 {path:?}: {e}"))?;
    println!("[启动] 控制接口: {path:?}");
    std::thread::Builder::new()
        .name("lvi-ctl".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                streams.lock().expect("streams").push(stream);
            }
        })
        .map_err(|e| format!("{e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 协调循环：连续会话（语音输入形态）
// ---------------------------------------------------------------------------

const FINAL_ID: u64 = u64::MAX;

fn coordinate(
    engine: &str,
    hotwords_cli: Option<String>,
    state: Arc<Mutex<UiState>>,
) -> Result<(), String> {
    println!("[启动] 加载识别引擎…（draft=最快 / final=质量 {engine}）");
    let draft = AsyncEngine::spawn("draft", crate::live::build_draft)?;
    let final_eng = AsyncEngine::spawn("final", crate::live::build_final)?;
    println!("== 识别线程就绪 ==");

    println!("[启动] 加载 VAD…");
    let mut vad = SpeechSegmenter::from_default_assets()
        .ok_or("silero VAD 缺失（~/models/linux-voice-input/silero-vad/）")?;

    println!("[启动] 初始化麦克风…");
    let mut mic: Box<dyn lvi_core::audio::AudioInput> = make_mic()?;

    let hotwords = load_hotwords(&hotwords_cli);
    if !hotwords.is_empty() {
        println!("热词表已加载 {} 条（终稿注入）", hotwords.len());
    }
    let hint_final = ContextHint {
        hotwords,
        paragraph: None,
    };
    let hint_plain = ContextHint::default();

    let mut post_rules = post::default_rules();
    let user_rules = post::load_user_rules(
        &PathBuf::from(std::env::var("HOME").unwrap_or_default())
            .join(".config/linux-voice-input/post-rules.toml"),
    );
    if !user_rules.is_empty() {
        println!("用户后处理规则 {} 条", user_rules.len());
        post_rules = user_rules;
        post_rules.extend(post::default_rules());
    }

    let final_silence = Duration::from_millis(
        (std::env::var("LVI_FINAL_SILENCE")
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(0.7)
            * 1000.0) as u64,
    );

    let streams = Arc::new(Mutex::new(Vec::<UnixStream>::new()));
    serve_socket(Arc::clone(&streams))?;
    let emit = |streams: &Arc<Mutex<Vec<UnixStream>>>, ev: &str, text: &str| {
        emit_event(streams, ev, text);
    };

    // 热键：切换 ibus 引擎 lvi ↔ 原输入源
    use global_hotkey::{GlobalHotKeyManager, GlobalHotKeyEvent, HotKeyState};
    let manager = GlobalHotKeyManager::new()
        .map_err(|e| format!("热键管理器失败（需 X11 会话）: {e}"))?;
    let hk: global_hotkey::hotkey::HotKey = "ctrl+alt+space"
        .parse()
        .map_err(|e| format!("热键解析失败: {e}"))?;
    manager.register(hk).map_err(|e| format!("热键注册失败: {e}"))?;
    println!("全局热键已注册: Ctrl+Alt+Space（切换 ibus 引擎 lvi）");
    let (hk_tx, hk_rx) = crossbeam_channel::bounded::<()>(16);
    std::thread::spawn(move || {
        for ev in GlobalHotKeyEvent::receiver() {
            if ev.state() == HotKeyState::Pressed && ev.id() == hk.id() && hk_tx.send(()).is_err()
            {
                break;
            }
        }
    });

    let (tick_tx, tick_rx) = crossbeam_channel::bounded::<()>(16);
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(100));
        if tick_tx.send(()).is_err() {
            break;
        }
    });

    let (audio_tx, audio_rx) = crossbeam_channel::bounded::<Vec<f32>>(1024);
    mic.start(audio_tx.clone()).map_err(|e| format!("{e}"))?;
    println!("● 语音输入就绪（连续模式）：说话即出 preedit，停顿后自动上屏");

    let mut phase = Phase::Idle;
    let mut pending_draft = String::new();
    let mut session_audio: Vec<f32> = Vec::new();
    let mut seg_submitted: u64 = 0;
    let mut last_result: Option<Instant> = None;
    let mut optimizing = false;
    // 终稿提交后的在途草稿结果丢弃阈值（防陈旧 preedit 复现）
    let mut drop_drafts_below: Option<u64> = None;
    let ibus_prev: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    loop {
        crossbeam_channel::select! {
            recv(hk_rx) -> _ => {
                let mut prev = ibus_prev.lock().unwrap();
                let cur = run_cmd("ibus engine").trim().to_string();
                if cur == "lvi" {
                    if let Some(p) = prev.take() {
                        let _ = run_cmd(&format!("ibus engine {p}"));
                        println!("已切回输入源: {p}");
                    }
                } else {
                    *prev = Some(cur);
                    let _ = run_cmd("ibus engine lvi");
                    println!("已切换到语音输入 (lvi)");
                }
            }
            recv(tick_rx) -> _ => {
                if !optimizing
                    && !pending_draft.is_empty()
                    && last_result.map(|t| t.elapsed() > final_silence).unwrap_or(false)
                {
                    optimizing = true;
                    phase = Phase::Optimizing;
                    state.lock().unwrap().phase = Phase::Optimizing;
                    emit(&streams, "state", "optimizing");
                    println!("◐ 润色中…");
                    let req_audio = std::mem::take(&mut session_audio);
                    drop_drafts_below = Some(seg_submitted);
                    final_eng.submit(FINAL_ID, req_audio, &hint_final);
                }
            }
            recv(audio_rx) -> msg => {
                if let Ok(chunk) = msg {
                    let level = chunk.iter().fold(0f32, |m, &x| m.max(x.abs()));
                    {
                        let mut u = state.lock().unwrap();
                        u.level = level;
                        if phase == Phase::Idle && level > 0.06 {
                            phase = Phase::Recording;
                            u.phase = Phase::Recording;
                            u.started_at.get_or_insert(Instant::now());
                        }
                    }
                    session_audio.extend_from_slice(&chunk);
                    for seg in vad.push(&chunk) {
                        draft.submit(seg_submitted, seg, &hint_plain);
                        seg_submitted += 1;
                    }
                }
            }
            recv(draft.res_rx) -> msg => {
                if let Ok((id, text, elapsed)) = msg {
                    if let Some(mark) = drop_drafts_below {
                        if id < mark {
                            continue; // 终稿已出，丢弃在途旧草稿
                        }
                        drop_drafts_below = None;
                    }
                    // 多语言幻觉过滤（假名/谚文 = 噪声误识别）
                    let text = post::strip_foreign_scripts(&text);
                    if !text.trim().is_empty() {
                        pending_draft.push_str(&text);
                        last_result = Some(Instant::now());
                        println!("  preedit+ 「{text}」（{elapsed:?}）");
                        emit(&streams, "partial", &pending_draft.clone());
                        {
                            let mut u = state.lock().unwrap();
                            u.phase = Phase::Recording;
                            u.draft = pending_draft.clone();
                        }
                    }
                }
            }
            recv(final_eng.res_rx) -> msg => {
                if let Ok((_id, text, elapsed)) = msg {
                    optimizing = false;
                    // 口头标点后处理 + 繁→简统一 + 防幻觉护栏
                    let text = post::apply(&post::to_simplified(&text), &post_rules);
                    let text = post::strip_foreign_scripts(&text);
                    let final_text = if !pending_draft.is_empty()
                        && text.chars().count() * 2 < pending_draft.chars().count()
                    {
                        println!("⚠ 终稿异常缩短（{text:?}），回退采用 preedit 文本");
                        pending_draft.clone()
                    } else {
                        text
                    };
                    println!("✓ 上屏：{final_text}（{elapsed:?}）");
                    emit(&streams, "final", &final_text);
                    pending_draft.clear();
                    session_audio.clear();
                    last_result = None;
                    phase = Phase::Idle;
                    {
                        let mut u = state.lock().unwrap();
                        u.phase = Phase::Idle;
                        u.draft.clear();
                        u.hint = "已上屏".into();
                        u.started_at = None;
                    }
                }
            }
        }
    }
}

fn run_cmd(cmd: &str) -> String {
    std::process::Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default()
}

fn load_hotwords(cli: &Option<String>) -> Vec<String> {
    if let Some(list) = cli {
        return list
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    let path = PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join(".config/linux-voice-input/hotwords.txt");
    std::fs::read_to_string(path)
        .map(|s| {
            s.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .collect()
        })
        .unwrap_or_default()
}
