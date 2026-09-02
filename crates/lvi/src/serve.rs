//! 定位：常驻语音输入服务，产品主形态。
//!
//! 功能：UDS 控制接口、流式草稿（静音门 + 分段定稿 + 尾部滚动）、终稿
//! ≤18s 分块润色（热词/口头标点/繁简/防幻觉护栏）、全局热键、药丸渲染。
//!
//! 设计原则：协调线程是唯一状态拥有者，永不被推理与慢客户端阻塞；
//! 会话状态即唯一事实源（音频、草稿、终稿都以它把关）；瞬时故障降级
//! 为事件，不杀死进程。
//!
//! 交互模型（输入法标准形态）：
//! 1. **热键门控**：Ctrl+Alt+Space 进入录音模式；不按就绝不录音
//! 2. **流式 preedit**：只对未定稿尾部（≤25s）滚动重识别，超出的最老分段
//!    顺次定稿（文本只增）；静音不触发识别——防长音频识别退化、延迟膨胀
//!    与噪声幻觉
//! 3. **回车触发润色**：用户按回车（IBus 引擎拦截）→ 终稿引擎全音频
//!    ≤18s 分块重识别（热词+后处理+防幻觉）→ commit 替换 preedit
//! 4. **Esc 取消**：清除 preedit，丢弃音频
//! 5. 草稿与终稿均为质量引擎（Qwen3）；SenseVoice 仅作模型缺失时兜底
//! 6. 药丸状态组件：override-redirect 顶层组件，永不夺焦点
//!
//! 控制接口：UDS/JSON 双向（`$XDG_RUNTIME_DIR/lvi-input.sock`）。

use crate::live::{make_mic, AsyncEngine, Phase, UiState};
use lvi_core::asr::ContextHint;
use lvi_core::post;
use lvi_platform_x11::pill::{PillEvent, PillOverlay, PillPhase};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub fn run(
    engine: &str,
    gui: bool,
    hotwords_cli: Option<String>,
    hotkey_combo: &str,
) -> Result<(), String> {
    let state = Arc::new(Mutex::new(UiState {
        phase: Phase::Idle,
        hint: "Ctrl+Alt+Space to start".into(),
        ..Default::default()
    }));
    let (err_tx, err_rx) = std::sync::mpsc::channel::<String>();
    let engine_owned = engine.to_string();
    let hk = hotkey_combo.to_string();
    let st = Arc::clone(&state);
    let pill = if gui {
        lvi_platform_x11::pill::PillOverlay::new().ok()
    } else {
        None
    };

    let coord = std::thread::Builder::new()
        .name("lvi-coord".into())
        .spawn(move || {
            if let Err(e) = coordinate(&engine_owned, hotwords_cli, &hk, pill, st) {
                let _ = err_tx.send(e);
            }
        })
        .map_err(|e| format!("thread spawn failed: {e}"))?;

    coord.join().map_err(|_| "coordinator thread crashed".to_string())?;
    err_rx.try_recv().map(Err).unwrap_or(Ok(()))
}

// ---------------------------------------------------------------------------
// UDS/JSON 控制接口：双向（daemon→引擎 事件；引擎→daemon 命令）
// ---------------------------------------------------------------------------

fn socket_path() -> Result<PathBuf, String> {
    // 只落在 XDG_RUNTIME_DIR（systemd 下 0700、tmpfs 按用户隔离）：
    // 这是本地 IPC 的信任边界，回退 /tmp 会让任意本地用户可伪装 daemon
    let runtime = std::env::var("XDG_RUNTIME_DIR")
        .map_err(|_| "XDG_RUNTIME_DIR not set (graphical session required); refusing unsafe socket path".to_string())?;
    Ok(PathBuf::from(runtime).join("lvi-input.sock"))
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
    let path = socket_path()?;
    let _ = std::fs::remove_file(&path);
    let listener =
        UnixListener::bind(&path).map_err(|e| format!("failed to bind control socket {path:?}: {e}"))?;
    // 仅属主可读写：事件流里含听写文本，且命令端可驱动注入
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("failed to chmod control socket: {e}"))?;
    println!("[init] control socket: {path:?} (0600)");
    std::thread::Builder::new()
        .name("lvi-ctl".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                // 写超时 200ms：慢/死客户端最多拖慢广播 200ms 后被剔除，
                // 协调线程永不阻塞；读侧走独立 clone，不受影响
                if stream.set_write_timeout(Some(Duration::from_millis(200))).is_err() {
                    continue;
                }
                let Ok(reader) = stream.try_clone() else { continue };
                streams.lock().expect("streams").push(stream);
                let cmd_tx = cmd_tx.clone();
                let _ = std::thread::Builder::new()
                    .name("lvi-ctl-read".into())
                    .spawn(move || {
                        for line in BufReader::new(reader).lines() {
                            let Ok(line) = line else { break };
                            // 协议为按行裸命令，精确匹配，防子串误触发
                            let cmd = match line.trim() {
                                "start" => "start",
                                "stop" | "finalize" => "finalize",
                                "cancel" => "cancel",
                                "engine-on" | "engine-off" => line.trim(),
                                _ => continue,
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
    hotkey_combo: &str,
    pill: Option<PillOverlay>,
    state: Arc<Mutex<UiState>>,
) -> Result<(), String> {
    println!("[init] loading engines (draft/final={engine}; SenseVoice as fallback)");
    let draft = AsyncEngine::spawn("draft", crate::live::build_draft)?;
    let final_engine = engine.to_string();
    let final_eng = AsyncEngine::spawn("final", move || crate::live::build_final(&final_engine))?;
    println!("== engines ready ==");

    println!("[init] microphone ready (capture starts per session)");
    let mut mic: Box<dyn lvi_core::audio::AudioInput> = make_mic()?;

    let hotwords = load_hotwords(&hotwords_cli);
    if !hotwords.is_empty() {
        println!("loaded {} hotwords (final stage)", hotwords.len());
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
        println!("loaded {} user post-rules", user_rules.len());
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
        .map_err(|e| format!("hotkey manager failed (X11 required): {e}"))?;
    let hk: global_hotkey::hotkey::HotKey = hotkey_combo
        .parse()
        .map_err(|e| format!("invalid hotkey '{hotkey_combo}': {e}"))?;
    manager.register(hk).map_err(|e| format!("hotkey register failed: {e}"))?;
    println!("global hotkey registered: {hotkey_combo} (start; press again to commit)");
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
    // 流式草稿：分段定稿 + 尾部滚动。
    // 整段无限重识别在长会话会退化（识别越吐越短 → 被单调门卡死 → 积压的
    // 旧话很晚才一次性涌出），因此：尾部长度封顶 DRAFT_SEGMENT，超出的最老
    // 一段顺次「定稿」（识别一次、文本只增）；单调门只作用于尾部。
    const DRAFT_SEGMENT: usize = 25 * 16_000;
    // 语音唤醒门限：自适应噪声基线（阈值 = 基线×2.5 + 绝对下限），随
    // 麦克风灵敏度与环境影响自动适应，不预设任何特定硬件。纯静音不触发
    // 识别——噪声常被幻觉成「没有」一类占位词，还会经单调门锁进基准。
    const NOISE_EMA: f32 = 0.1;
    const SPEECH_RATIO: f32 = 2.5;
    const SPEECH_ABS_FLOOR: f32 = 0.01;
    let mut settled_draft = String::new(); // 已定稿分段文本（只增）
    let mut draft_from = 0usize; // session_audio 中未定稿尾部的起点
    let mut tail_text = String::new(); // 当前尾部最近一次识别文本
    let mut seg_next_id: u64 = 0; // 定稿请求 id（≥1；0 保留给尾部滚动）
    let mut seg_inflight: Option<(u64, usize)> = None;
    let mut speech_seen = false; // 本会话是否出现过语音级电平
    let mut engine_active = false; // 语音输入源是否处于激活态（引擎上报）
    let mut noise_ref = 0.004f32; // 环境噪声基线（会话内自适应）
    // 终稿代际：每次 finalize 递增，取消（Optimizing 中）也递增作废在途结果，
    // 迟到的旧代结果一律丢弃——防串台进新会话的拼接文本
    let mut final_gen: u64 = 0;
    let mut final_queue: std::collections::VecDeque<Vec<f32>> = std::collections::VecDeque::new();
    let mut final_texts: Vec<String> = Vec::new();
    let mut tick_count: u64 = 0;

    // 会话复位：开新会话前清空全部流式草稿状态
    let reset_draft_state = |settled: &mut String, from: &mut usize, tail: &mut String,
                             seg: &mut Option<(u64, usize)>, seen: &mut bool,
                             noise: &mut f32| {
        settled.clear();
        *from = 0;
        tail.clear();
        *seg = None;
        *seen = false;
        *noise = 0.004;
    };

    loop {
        crossbeam_channel::select! {
            recv(hk_rx) -> _ => match session {
                // 全局热键只在语音输入源激活时生效：否则文字落不进输入框
                // （IBus 不向非激活引擎递交 preedit/commit），白白采集还会
                // 与其它输入法的快捷键冲突
                Session::Idle if engine_active => {
                    if let Some(p) = pill.as_ref() {
                        p.show_bottom_center().map_err(|e| format!("{e}"))?;
                    }
                    session_audio.clear();
                    pending_draft.clear();
                    reset_draft_state(&mut settled_draft, &mut draft_from, &mut tail_text,
                        &mut seg_inflight, &mut speech_seen, &mut noise_ref);
                    mic.start(audio_tx.clone()).map_err(|e| format!("{e}"))?;
                    session = Session::Recording;
                    audio_dirty = true;
                    {
                        let mut u = state.lock().unwrap();
                        u.phase = Phase::Recording;
                        u.draft.clear();
                        u.started_at = Some(Instant::now());
                        u.hint = "recording… Enter to commit, Esc to cancel".into();
                    }
                    emit(&streams, "state", "recording");
                    println!("[rec] recording started (streaming preedit)");
                }
                Session::Idle => {
                    println!("[hotkey] ignored: voice input source not active");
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
                    ("engine-on", _) => {
                        engine_active = true;
                        println!("[engine] voice input source active");
                    }
                    ("engine-off", _) => {
                        engine_active = false;
                        println!("[engine] voice input source inactive");
                    }
                    ("start", Session::Idle) => {
                        if let Some(p) = pill.as_ref() {
                            p.show_bottom_center().map_err(|e| format!("{e}"))?;
                        }
                        session_audio.clear();
                        pending_draft.clear();
                        reset_draft_state(&mut settled_draft, &mut draft_from, &mut tail_text,
                            &mut seg_inflight, &mut speech_seen, &mut noise_ref);
                        mic.start(audio_tx.clone()).map_err(|e| format!("{e}"))?;
                        session = Session::Recording;
                        audio_dirty = true;
                        {
                            let mut u = state.lock().unwrap();
                            u.phase = Phase::Recording;
                            u.draft.clear();
                            u.started_at = Some(Instant::now());
                            u.hint = "recording… Enter to commit, Esc to cancel".into();
                        }
                        emit(&streams, "state", "recording");
                        println!("[rec] recording started (streaming preedit)");
                    }
                    // 回车或切走输入源：停止采集 → 全音频润色上屏
                    ("finalize", Session::Recording) | ("stop", Session::Recording) => {
                        let _ = mic.stop();
                        while let Ok(chunk) = audio_rx.try_recv() {
                            session_audio.extend_from_slice(&chunk);
                        }
                        session = Session::Optimizing;
                        {
                            let mut u = state.lock().unwrap();
                            u.phase = Phase::Optimizing;
                            u.hint = "polishing…".into();
                        }
                        emit(&streams, "state", "optimizing");
                        println!("[commit] Enter → polishing…");
                        let mut req_audio = std::mem::take(&mut session_audio);
                        // 长会话分块润色：终稿引擎整段吃长音频会被 decoder 截断成
                        // 幻觉/空文本，拆 ≤18s 逐块顺序润色，final 分支收割
                        // final_queue 后拼接。
                        const FINAL_CHUNK: usize = 18 * 16_000;
                        final_gen += 1;
                        final_queue.clear();
                        final_texts.clear();
                        if req_audio.len() > FINAL_CHUNK {
                            println!(
                                "  long audio {}s → {} polish chunks",
                                req_audio.len() / 16_000,
                                req_audio.len().div_ceil(FINAL_CHUNK)
                            );
                            let tail = req_audio.split_off(FINAL_CHUNK);
                            final_queue
                                .extend(tail.chunks(FINAL_CHUNK).map(<[f32]>::to_vec));
                        }
                        final_eng.submit(final_gen, req_audio, &hint_final);
                    }
                    ("stop", Session::Idle) => {}
                    ("cancel", Session::Optimizing) => {
                        // 润色中取消：代际 +1 作废在途/排队结果
                        final_gen += 1;
                        final_queue.clear();
                        final_texts.clear();
                        session = Session::Idle;
                        emit(&streams, "cancelled", "");
                        {
                            let mut u = state.lock().unwrap();
                            u.phase = Phase::Idle;
                            u.hint = "cancelled".into();
                            u.started_at = None;
                        }
                        println!("[cancel] cancelled");
                    }
                    ("cancel", _) => {
                        let _ = mic.stop();
                        session = Session::Idle;
                        emit(&streams, "cancelled", "");
                        {
                            let mut u = state.lock().unwrap();
                            u.phase = Phase::Idle;
                            u.draft.clear();
                            u.hint = "cancelled".into();
                            u.started_at = None;
                        }
                        println!("[cancel] cancelled");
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
                        if !speech_seen {
                            if level > noise_ref * SPEECH_RATIO + SPEECH_ABS_FLOOR {
                                speech_seen = true;
                            } else {
                                noise_ref = (1.0 - NOISE_EMA) * noise_ref + NOISE_EMA * level;
                            }
                        }
                        session_audio.extend_from_slice(&chunk);
                        audio_dirty = true;
                    }
                }
            }
            recv(tick_rx) -> _ => {
                tick_count += 1;
                // 录音中定期打印采集状态（诊断用，5s 一次防刷屏）
                if session == Session::Recording && tick_count % 50 == 0 {
                    let level = state.lock().unwrap().level;
                    println!("  [mic] level {:.4} | samples {}", level, session_audio.len());
                }
                // 麦克风线程意外死亡（设备拔出/服务重启）：结束会话而非僵死，
                // 也避免下次 start 报「采集已在运行」后 `?` 杀死整个 daemon
                if session == Session::Recording && !mic.is_alive() {
                    println!("[mic] capture thread exited, ending session");
                    let _ = mic.stop();
                    session = Session::Idle;
                    emit(&streams, "cancelled", "");
                    {
                        let mut u = state.lock().unwrap();
                        u.phase = Phase::Idle;
                        u.hint = "microphone unavailable, session ended".into();
                        u.started_at = None;
                    }
                }
                // 流式草稿：只处理未定稿尾部（≤25s）；有语音才出手。
                // 超长尾先定稿最老一段（识别一次、文本只增），其余继续滚动。
                let tail_start = draft_from.min(session_audio.len());
                let tail_len = session_audio.len() - tail_start;
                if session == Session::Recording && tail_len > 0 {
                    if tail_len > DRAFT_SEGMENT && seg_inflight.is_none() {
                        seg_next_id += 1;
                        let seg = session_audio[tail_start..tail_start + DRAFT_SEGMENT].to_vec();
                        draft.submit(seg_next_id, seg, &hint_plain);
                        seg_inflight = Some((seg_next_id, DRAFT_SEGMENT));
                        println!(
                            "  draft: settled a {}s segment ({}s settled)",
                            DRAFT_SEGMENT / 16_000,
                            tail_start / 16_000
                        );
                    }
                    if audio_dirty
                        && !draft_inflight
                        && (speech_seen || !tail_text.is_empty())
                    {
                        draft_inflight = true;
                        audio_dirty = false;
                        draft.submit(0, session_audio[tail_start..].to_vec(), &hint_plain);
                    }
                }
                // 药丸点击：主体=开始/提交，✕=取消（经命令通道走统一处理）
                if let Some(p) = pill.as_ref() {
                    while let Some(ev) = p.try_event() {
                        let cmd = match ev {
                            PillEvent::Toggle if session == Session::Recording => "finalize",
                            PillEvent::Toggle => "start",
                            PillEvent::Cancel => "cancel",
                        };
                        let _ = cmd_tx.send(cmd.into());
                    }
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
                // 引擎线程退出（panic 后发送端销毁）：干净退出而非 100% CPU 忙转
                let Ok((id, text, elapsed)) = msg else {
                    return Err("draft engine thread exited".into());
                };
                let text = post::strip_foreign_scripts(&text);
                if id > 0 {
                    // 定稿分段结果：文本只增；尾部窗口前移，旧尾文本作废
                    if seg_inflight.map(|(sid, _)| sid) == Some(id) {
                        if !text.is_empty() {
                            settled_draft.push_str(&text);
                        }
                        if let Some((_, len)) = seg_inflight.take() {
                            draft_from = (draft_from + len).min(session_audio.len());
                        }
                        tail_text.clear();
                    }
                } else {
                    // 尾部滚动结果：空识别（纯静音）不覆盖已有内容
                    draft_inflight = false;
                    if session != Session::Recording {
                        continue; // 会话已结束，丢弃迟到滚动结果
                    }
                    if !text.is_empty() && text.chars().count() >= tail_text.chars().count() {
                        println!("  preedit: \"{text}\" ({elapsed:?})");
                        tail_text = text;
                    }
                }
                // 组装完整 preedit（已定稿 + 尾部），单调门防闪烁
                let full = format!("{settled_draft}{tail_text}");
                if !full.is_empty()
                    && full.chars().count() >= pending_draft.chars().count()
                    && full != pending_draft
                {
                    emit(&streams, "partial", &full);
                    pending_draft = full.clone();
                    {
                        let mut u = state.lock().unwrap();
                        u.draft = full;
                        u.hint = "recording… Enter to commit, Esc to cancel".into();
                    }
                }
            }
            recv(final_eng.res_rx) -> msg => {
                let Ok((id, text, _elapsed)) = msg else {
                    return Err("final engine thread exited".into());
                };
                if id != final_gen {
                    continue; // 已取消/过期会话的迟到结果，整代作废
                }
                final_texts.push(post::strip_foreign_scripts(&text));
                if let Some(next) = final_queue.pop_front() {
                    final_eng.submit(final_gen, next, &hint_final);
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
                    println!("warning: final much shorter than draft ({text:?}), using preedit");
                    text = pending_draft.clone();
                }
                println!("✓ committed: {text}");
                emit(&streams, "final", &text);
                {
                    let mut u = state.lock().unwrap();
                    u.phase = Phase::Idle;
                    u.draft = text.clone();
                    u.hint = format!("✓ committed ({} chunks)", final_texts.len());
                    u.started_at = None;
                }
                final_texts.clear();
            }
        }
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
