//! `lvi daemon`：常驻语音输入服务（Roadmap M1，ADR-013）。
//!
//! 交互模型（用户定稿，输入法标准形态）：
//! 1. **热键门控**：Ctrl+Alt+Space 进入录音模式；不按就绝不录音
//! 2. **实时流式 preedit**：说话过程中，每 ~250ms 把整段会话音频重新识别、
//!    **整段替换** preedit——文字随语音实时出现并持续自我修正（用户明确
//!    接受"删了重替换"，要求第一声之后尽快出字）
//! 3. **回车触发润色**：用户按回车（IBus 引擎拦截）→ 终稿引擎全音频重识别
//!    （热词+后处理+防幻觉）→ commit 替换 preedit；不自动润色
//! 4. **Esc 取消**：清除 preedit，丢弃音频
//!
//! 控制接口：UDS/JSON 双向（`$XDG_RUNTIME_DIR/lvi-input.sock`），
//! 事件下行 partial/final/state/cancelled，命令上行 finalize/cancel。

use crate::live::{make_mic, AsyncEngine, Phase, UiState};
use lvi_core::asr::ContextHint;
use lvi_core::post;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub fn run(engine: &str, gui: bool, hotwords_cli: Option<String>) -> Result<(), String> {
    let state = Arc::new(Mutex::new(UiState {
        phase: Phase::Idle,
        hint: "Ctrl+Alt+Space 开始语音输入".into(),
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
// UDS/JSON 控制接口：双向（daemon→引擎 事件；引擎→daemon 命令）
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

fn serve_socket(
    streams: Arc<Mutex<Vec<UnixStream>>>,
    cmd_tx: crossbeam_channel::Sender<String>,
) -> Result<(), String> {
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
                streams.lock().expect("streams").push(stream.try_clone().expect("clone"));
                // 每连接一个读取线程：解析引擎上行命令
                let cmd_tx = cmd_tx.clone();
                let Ok(reader) = stream.try_clone() else { continue };
                let _ = std::thread::Builder::new()
                    .name("lvi-ctl-read".into())
                    .spawn(move || {
                        for line in BufReader::new(reader).lines() {
                            let Ok(line) = line else { break };
                            // JSON: {"cmd":"finalize"|"cancel"}
                            let cmd = if line.contains("finalize") {
                                "finalize"
                            } else if line.contains("cancel") {
                                "cancel"
                            } else {
                                continue;
                            };
                            if cmd_tx.send(cmd.into()).is_err() {
                                break;
                            }
                        }
                    });
            }
        })
        .map_err(|e| format!("{e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 协调循环：热键门控 + 实时流式 preedit + 回车润色
// ---------------------------------------------------------------------------

const FINAL_ID: u64 = u64::MAX;
const DRAFT_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Session {
    /// 未录音（麦克风关闭）。
    Idle,
    /// 录音中：持续累积音频 + 滚动重识别。
    Recording,
    /// 回车已按：终稿润色中。
    Optimizing,
}

fn coordinate(
    engine: &str,
    hotwords_cli: Option<String>,
    state: Arc<Mutex<UiState>>,
) -> Result<(), String> {
    println!("[启动] 加载识别引擎…（草稿与终稿均为质量引擎 {engine}，SenseVoice 仅作降级兜底）");
    let draft = AsyncEngine::spawn("draft", crate::live::build_final)?;
    let final_eng = AsyncEngine::spawn("final", crate::live::build_final)?;
    println!("== 识别线程就绪 ==");

    println!("[启动] 初始化麦克风…（会话激活后才采集）");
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
        let mut all = user_rules;
        all.extend(post_rules);
        post_rules = all;
    }

    // UDS 控制接口（双向）
    let streams = Arc::new(Mutex::new(Vec::<UnixStream>::new()));
    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded::<String>();
    serve_socket(Arc::clone(&streams), cmd_tx.clone())?;
    let emit = |streams: &Arc<Mutex<Vec<UnixStream>>>, ev: &str, text: &str| {
        emit_event(streams, ev, text);
    };

    // 热键：门控录音会话
    use global_hotkey::{GlobalHotKeyManager, GlobalHotKeyEvent, HotKeyState};
    let manager = GlobalHotKeyManager::new()
        .map_err(|e| format!("热键管理器失败（需 X11 会话）: {e}"))?;
    let hk: global_hotkey::hotkey::HotKey = "ctrl+alt+space"
        .parse()
        .map_err(|e| format!("热键解析失败: {e}"))?;
    manager.register(hk).map_err(|e| format!("热键注册失败: {e}"))?;
    println!("全局热键已注册: Ctrl+Alt+Space（开始语音输入；录音中按下=提交润色）");
    let (hk_tx, hk_rx) = crossbeam_channel::bounded::<()>(16);
    std::thread::spawn(move || {
        for ev in GlobalHotKeyEvent::receiver() {
            if ev.state() == HotKeyState::Pressed && ev.id() == hk.id() && hk_tx.send(()).is_err()
            {
                break;
            }
        }
    });

    // 节拍：滚动重识别驱动（250ms）
    let (tick_tx, tick_rx) = crossbeam_channel::bounded::<()>(64);
    std::thread::spawn(move || loop {
        std::thread::sleep(DRAFT_INTERVAL);
        if tick_tx.send(()).is_err() {
            break;
        }
    });

    let (audio_tx, audio_rx) = crossbeam_channel::unbounded::<Vec<f32>>();

    let mut session = Session::Idle;
    let mut mic_on = false;
    let mut session_audio: Vec<f32> = Vec::new();
    let mut audio_dirty = false; // 上次草稿解码后有新音频
    let mut draft_inflight = false;
    let mut final_inflight = false;
    let mut discard_final = false;

    loop {
        // 会话状态映射到 UI 快照
        {
            let mut u = state.lock().unwrap();
            u.phase = match session {
                Session::Idle => Phase::Idle,
                Session::Recording => Phase::Recording,
                Session::Optimizing => Phase::Optimizing,
            };
        }

        crossbeam_channel::select! {
            recv(hk_rx) -> _ => match session {
                Session::Idle => {
                    session_audio.clear();
                    mic.start(audio_tx.clone()).map_err(|e| format!("{e}"))?;
                    mic_on = true;
                    session = Session::Recording;
                    audio_dirty = true;
                    {
                        let mut u = state.lock().unwrap();
                        u.phase = Phase::Recording;
                        u.draft.clear();
                        u.started_at = Some(Instant::now());
                        u.hint = "录音中… 回车上屏 · Esc 取消".into();
                    }
                    emit(&streams, "state", "recording");
                    println!("● 录音开始（流式 preedit 中）");
                }
                Session::Recording => {
                    // 录音中按热键 = 等效回车（提交润色）
                    if cmd_tx.send("finalize".into()).is_err() { /* 忽略 */ }
                }
                Session::Optimizing => { /* 润色中忽略 */ }
            },
            recv(cmd_rx) -> msg => {
                let Ok(cmd) = msg else {
                    // 控制接口全部断开（无引擎连接）：会话继续，等重连
                    continue;
                };
                match (cmd.as_str(), session) {
                    ("finalize", Session::Recording) => {
                        mic_on = false;
                        let _ = mic.stop();
                        // 收割尾部音频
                        while let Ok(chunk) = audio_rx.try_recv() {
                            session_audio.extend_from_slice(&chunk);
                        }
                        session = Session::Optimizing;
                        discard_final = false;
                        final_inflight = true;
                        {
                            let mut u = state.lock().unwrap();
                            u.phase = Phase::Optimizing;
                            u.hint = "润色中…".into();
                        }
                        emit(&streams, "state", "optimizing");
                        println!("↵ 回车 → 润色中…");
                        let req_audio = std::mem::take(&mut session_audio);
                        final_eng.submit(FINAL_ID, req_audio, &hint_final);
                    }
                    ("finalize", Session::Optimizing) => { /* 已在润色 */ }
                    ("finalize", Session::Idle) => { /* 无会话 */ }
                    ("cancel", _) => {
                        mic_on = false;
                        let _ = mic.stop();
                        session = Session::Idle;
                        discard_final = session == Session::Optimizing || discard_final;
                        if session == Session::Idle {
                            discard_final = false;
                        }
                        emit(&streams, "cancelled", "");
                        {
                            let mut u = state.lock().unwrap();
                            u.phase = Phase::Idle;
                            u.draft.clear();
                            u.hint = "已取消".into();
                            u.started_at = None;
                        }
                        println!("✕ 已取消");
                    }
                    _ => {}
                }
            },
            recv(audio_rx) -> msg => {
                if mic_on {
                    if let Ok(chunk) = msg {
                        let level = chunk.iter().fold(0f32, |m, &x| m.max(x.abs()));
                        state.lock().unwrap().level = level;
                        session_audio.extend_from_slice(&chunk);
                        audio_dirty = true;
                    }
                } else {
                    // 非录音期到达的音频（竞态尾包）：丢弃
                    let _ = msg;
                }
            },
            recv(tick_rx) -> _ => {
                // 滚动重识别：录音中 + 有新音频 + 上一次草稿解码已完成
                if session == Session::Recording
                    && audio_dirty
                    && !draft_inflight
                    && !session_audio.is_empty()
                {
                    draft_inflight = true;
                    audio_dirty = false;
                    draft.submit(0, session_audio.clone(), &hint_plain);
                }
            }
            recv(draft.res_rx) -> msg => {
                draft_inflight = false;
                if let Ok((_id, text, elapsed)) = msg {
                    // 滚动识别的文本整段替换 preedit（用户接受"删了重替换"）
                    let text = post::strip_foreign_scripts(&text);
                    if text.trim().is_empty() {
                        continue;
                    }
                    println!("  preedit⟳ 「{text}」（{elapsed:?}）");
                    emit(&streams, "partial", &text);
                    {
                        let mut u = state.lock().unwrap();
                        u.draft = text.clone();
                        u.hint = "录音中… 回车上屏 · Esc 取消".into();
                    }
                }
            },
            recv(final_eng.res_rx) -> msg => {
                if let Ok((_id, text, elapsed)) = msg {
                    final_inflight = false;
                    let was_discard = discard_final;
                    discard_final = false;
                    session = Session::Idle;
                    if was_discard {
                        println!("终稿已随取消丢弃");
                        {
                            let mut u = state.lock().unwrap();
                            u.phase = Phase::Idle;
                            u.hint = "已取消".into();
                            u.started_at = None;
                        }
                        continue;
                    }
                    // 口头标点 + 繁→简 + 防幻觉护栏
                    let text = post::apply(&post::to_simplified(&text), &post_rules);
                    let text = post::strip_foreign_scripts(&text);
                    println!("✓ 上屏：{text}（{elapsed:?}）");
                    emit(&streams, "final", &text);
                    {
                        let mut u = state.lock().unwrap();
                        u.phase = Phase::Idle;
                        u.draft = text;
                        u.hint = "✓ 已上屏".into();
                        u.started_at = None;
                    }
                }
            },
        }
        let _ = (final_inflight, mic_on);
    }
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
