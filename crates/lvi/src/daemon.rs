//! `lvi daemon`：常驻语音输入服务（Roadmap M1，ADR-013）。
//!
//! 交互模型（用户定稿，输入法标准形态）：
//! 1. **热键门控**：Ctrl+Alt+Space 进入录音模式；不按就绝不录音
//! 2. **滚动流式 preedit**：录音中每 250ms 将整段会话音频重识别、
//!    **整段替换** preedit（IBus 原生光标处内联，跟随光标；用户明确接受
//!    "删了重替换"，要求第一声之后尽快出字）；不做固定秒数机械切块
//! 3. **回车触发润色**：用户按回车（IBus 引擎拦截）→ 终稿引擎全音频重识别
//!    （热词+后处理+防幻觉）→ commit 替换 preedit；不自动润色
//! 4. **Esc 取消**：清除 preedit，丢弃音频
//! 5. 草稿与终稿均为质量引擎（Qwen3）；SenseVoice 仅作模型缺失时兜底
//! 6. 药丸状态组件：override-redirect 顶层组件，永不夺焦点
//!
//! 控制接口：UDS/JSON 双向（`$XDG_RUNTIME_DIR/lvi-input.sock`）。

use crate::live::{make_mic, AsyncEngine, Phase, UiState};
use lvi_core::asr::ContextHint;
use lvi_core::post;
use lvi_platform_x11::pill::{PillOverlay, PillPhase};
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
    let pill = if gui {
        lvi_platform_x11::pill::PillOverlay::new().ok()
    } else {
        None
    };

    let coord = std::thread::Builder::new()
        .name("lvi-coord".into())
        .spawn(move || {
            if let Err(e) = coordinate(&engine_owned, hotwords_cli, pill, st) {
                let _ = err_tx.send(e);
            }
        })
        .map_err(|e| format!("线程创建失败: {e}"))?;

    coord.join().map_err(|_| "协调线程崩溃".to_string())?;
    err_rx.try_recv().map(Err).unwrap_or(Ok(()))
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
                let cmd_tx = cmd_tx.clone();
                let Ok(reader) = stream.try_clone() else { continue };
                let _ = std::thread::Builder::new()
                    .name("lvi-ctl-read".into())
                    .spawn(move || {
                        for line in BufReader::new(reader).lines() {
                            let Ok(line) = line else { break };
                            let cmd = if line.contains("finalize") {
                                "finalize"
                            } else if line.contains("cancel") {
                                "cancel"
                            } else if line.contains("start") {
                                "start"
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
// 协调循环：热键门控 + 滚动流式 preedit + 回车润色
// ---------------------------------------------------------------------------

const FINAL_ID: u64 = u64::MAX;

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
    pill: Option<PillOverlay>,
    state: Arc<Mutex<UiState>>,
) -> Result<(), String> {
    println!("[启动] 加载识别引擎…（草稿与终稿均为 {engine}，SenseVoice 仅作降级兜底）");
    let draft = AsyncEngine::spawn("draft", crate::live::build_draft)?;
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

    // 节拍：滚动重识别驱动 + 药丸动画刷新（100ms）
    let (tick_tx, tick_rx) = crossbeam_channel::bounded::<()>(64);
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(100));
        if tick_tx.send(()).is_err() {
            break;
        }
    });

    let (audio_tx, audio_rx) = crossbeam_channel::unbounded::<Vec<f32>>();

    let mut session = Session::Idle;
    let mut session_audio: Vec<f32> = Vec::new();
    let mut pending_draft = String::new();
    let mut audio_dirty = false;
    let mut draft_inflight = false;
    let mut discard_final = false;
    let mut final_queue: std::collections::VecDeque<Vec<f32>> = std::collections::VecDeque::new();
    let mut final_texts: Vec<String> = Vec::new();

    loop {
        crossbeam_channel::select! {
            recv(hk_rx) -> _ => match session {
                Session::Idle => {
                    if let Some(p) = pill.as_ref() {
                        p.show_bottom_center().map_err(|e| format!("{e}"))?;
                    }
                    session_audio.clear();
                    pending_draft.clear();
                    mic.start(audio_tx.clone()).map_err(|e| format!("{e}"))?;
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
                    if cmd_tx.send("finalize".into()).is_err() {}
                }
                Session::Optimizing => {}
            },
            recv(cmd_rx) -> msg => {
                let Ok(cmd) = msg else {
                    continue;
                };
                match (cmd.as_str(), session) {
                    // 引擎启用（切到 lvi 输入源）：开麦进入录音
                    ("start", Session::Idle) => {
                        if let Some(p) = pill.as_ref() {
                            p.show_bottom_center().map_err(|e| format!("{e}"))?;
                        }
                        session_audio.clear();
                        pending_draft.clear();
                        mic.start(audio_tx.clone()).map_err(|e| format!("{e}"))?;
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
                    // 回车或切走输入源：停止采集 → 全音频润色上屏
                    ("finalize", Session::Recording) | ("stop", Session::Recording) => {
                        mic_on_off(&mut mic, false);
                        while let Ok(chunk) = audio_rx.try_recv() {
                            session_audio.extend_from_slice(&chunk);
                        }
                        session = Session::Optimizing;
                        {
                            let mut u = state.lock().unwrap();
                            u.phase = Phase::Optimizing;
                            u.hint = "润色中…".into();
                        }
                        emit(&streams, "state", "optimizing");
                        println!("↵ 回车 → 润色中…");
                        let mut req_audio = std::mem::take(&mut session_audio);
                        // 长会话分块润色：终稿引擎整段吃长音频会被 decoder 截断成
                        // 幻觉/空文本，拆 ≤18s 逐块顺序润色，final 分支收割
                        // final_queue 后拼接。
                        const FINAL_CHUNK: usize = 18 * 16_000;
                        final_queue.clear();
                        final_texts.clear();
                        if req_audio.len() > FINAL_CHUNK {
                            println!(
                                "  长音频 {}s → {} 块润色",
                                req_audio.len() / 16_000,
                                req_audio.len().div_ceil(FINAL_CHUNK)
                            );
                            let tail = req_audio.split_off(FINAL_CHUNK);
                            final_queue
                                .extend(tail.chunks(FINAL_CHUNK).map(<[f32]>::to_vec));
                        }
                        final_eng.submit(FINAL_ID, req_audio, &hint_final);
                    }
                    ("stop", Session::Idle) => {}
                    ("cancel", Session::Optimizing) => {
                        // 润色中取消：丢弃终稿
                        discard_final = true;
                        session = Session::Idle;
                        emit(&streams, "cancelled", "");
                        {
                            let mut u = state.lock().unwrap();
                            u.phase = Phase::Idle;
                            u.hint = "已取消".into();
                            u.started_at = None;
                        }
                        println!("✕ 已取消");
                    }
                    ("cancel", _) => {
                        mic_on_off(&mut mic, false);
                        session = Session::Idle;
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
            }
            recv(audio_rx) -> msg => {
                // 会话状态就是唯一事实：仅录音中收块；提交/取消后的迟到块丢弃
                if session == Session::Recording {
                    if let Ok(chunk) = msg {
                        let level = chunk.iter().fold(0f32, |m, &x| m.max(x.abs()));
                        state.lock().unwrap().level = level;
                        session_audio.extend_from_slice(&chunk);
                        audio_dirty = true;
                    }
                }
            }
            recv(tick_rx) -> _ => {
                // 录音中定期打印采集状态（诊断用）
                if session == Session::Recording {
                    let level = state.lock().unwrap().level;
                    let samples = session_audio.len();
                    println!("  [mic] 电平 {:.4} | 采样 {} | 分块等待 {}", level, samples, if audio_dirty { "有" } else { "无" });
                }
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
                // 药丸刷新（脉冲/电平/spinner）
                if let Some(p) = pill.as_ref() {
                    let level = state.lock().unwrap().level;
                    let pp = match session {
                        Session::Idle => PillPhase::Hidden,
                        Session::Recording => PillPhase::Recording,
                        Session::Optimizing => PillPhase::Optimizing,
                    };
                    if pp == PillPhase::Hidden {
                        let _ = p.hide();
                    } else {
                        let _ = p.update(pp, level);
                    }
                }
            }
            recv(draft.res_rx) -> msg => {
                draft_inflight = false;
                if let Ok((_id, text, elapsed)) = msg {
                    if session != Session::Recording {
                        continue; // 会话已结束，丢弃迟到草稿
                    }
                    // 多语言幻觉过滤（假名/谚文 = 噪声误识别）
                    let text = post::strip_foreign_scripts(&text);
                    if text.trim().is_empty() {
                        continue;
                    }
                    // preedit 单调增长：识别文本只会变长不会缩短（防止闪烁）
                    if text.chars().count() >= pending_draft.chars().count() {
                        println!("  preedit⟳ 「{text}」（{elapsed:?}）");
                        emit(&streams, "partial", &text);
                        // 维护防幻觉护栏的基准：最后一份已上屏草稿
                        pending_draft = text.clone();
                        {
                            let mut u = state.lock().unwrap();
                            u.draft = text.clone();
                            u.hint = "录音中… 回车上屏 · Esc 取消".into();
                        }
                    }
                }
            }
            recv(final_eng.res_rx) -> msg => {
                if let Ok((_id, text, _elapsed)) = msg {
                    if discard_final {
                        // 润色中已取消：丢弃本轮全部结果（含未跑的分块），不上屏
                        discard_final = false;
                        final_texts.clear();
                        final_queue.clear();
                        println!("✕ 丢弃已取消的润色结果");
                        continue;
                    }
                    final_texts.push(post::strip_foreign_scripts(&text));
                    if let Some(next) = final_queue.pop_front() {
                        final_eng.submit(FINAL_ID, next, &hint_final);
                        continue;
                    }
                    session = Session::Idle;
                    // 全部分块完成：拼接 + 口头标点 + 繁→简 + 防幻觉护栏
                    let mut text = post::apply(
                        &post::to_simplified(&final_texts.concat()),
                        &post_rules,
                    );
                    text = post::strip_foreign_scripts(&text);
                    // 防幻觉护栏：终稿异常缩短（< 草稿一半）是截断/解码幻觉特征，
                    // 回退采用草稿——宁要粗糙的真话，不要漂亮的胡说。
                    // 纯标点草稿不算数（静音会话的「。」不该被当成稿子上屏）。
                    if has_content(&pending_draft)
                        && text.chars().count() * 2 < pending_draft.chars().count()
                    {
                        println!("⚠ 终稿异常缩短（{text:?}），回退采用 preedit");
                        text = pending_draft.clone();
                    }
                    println!("✓ 上屏：{text}");
                    emit(&streams, "final", &text);
                    {
                        let mut u = state.lock().unwrap();
                        u.phase = Phase::Idle;
                        u.draft = text.clone();
                        u.hint = format!("✓ 已上屏（{} 块）", final_texts.len());
                        u.started_at = None;
                    }
                    final_texts.clear();
                }
            }
        }
    }
}

fn mic_on_off(mic: &mut Box<dyn lvi_core::audio::AudioInput>, on: bool) {
    if on {
        let _ = mic; // 启动经 start()；此处预留对称接口
    } else {
        let _ = mic.stop();
    }
}

/// 草稿是否含实义内容（字母/数字/CJK）——纯标点噪声不算，
/// 避免静音会话把「。」这类噪声草稿当真稿上屏。
fn has_content(s: &str) -> bool {
    s.chars().any(char::is_alphanumeric)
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
