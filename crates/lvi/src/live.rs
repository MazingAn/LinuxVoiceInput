//! `lvi live`：真实麦克风 + 全局热键 + 文本注入的可上手测试模式。
//!
//! 全部走库路线（ADR-003/004/011/012）：
//! - 音频：cpal（feature `mic`，RT 回调只写 SPSC 环形缓冲，消费线程转换交付）
//! - 热键：global-hotkey（XGrabKey，Ctrl+Alt+Space，Toggle 语义）
//! - 注入：TextInjectorX11（enigo x11rb，草稿增量按键；提交后退格清稿换终稿）
//! - 状态机：SessionMachine（协调循环 = 本线程，ADR-004 唯一状态拥有者）
//!
//! 交互（ADR-012 Toggle）：Ctrl+Alt+Space 开始 → 说话（草稿随停顿上屏）→
//! 再按提交 → 整体优化 → 替换。Ctrl+C 退出（本轮取消路径留待悬浮窗按钮）。
//!
//! 无 `mic` feature 编译时，live 模式给出明确的构建指引错误。

use lvi_core::asr::{AsrProvider, AsrRouter, ContextHint, TranscribeRequest};
use lvi_core::session::{Command, InputEvent, Mode, SessionMachine};
use lvi_engine_sherpa::{Qwen3Provider, SenseVoiceProvider, SpeechSegmenter};

pub fn run(engine: &str, inject: bool) -> Result<(), String> {
    // ---- 降级链组装（ADR-009）----
    let mut providers: Vec<Box<dyn AsrProvider>> = Vec::new();
    match engine {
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
        other => return Err(format!("未知引擎: {other}")),
    }
    if providers.is_empty() {
        return Err("无可用引擎：模型缺失（~/models/linux-voice-input/）".into());
    }
    let router = AsrRouter::new(providers);
    println!("== 冒烟预检 ==");
    for (id, r) in router.preflight() {
        println!("  {id}: {}", r.is_ok().then(|| "OK").unwrap_or("FAIL"));
    }

    let mut vad = SpeechSegmenter::from_default_assets()
        .ok_or("silero VAD 缺失（~/models/linux-voice-input/silero-vad/）")?;

    // ---- 端口装配（ADR-011）----
    let mut mic: Box<dyn lvi_core::audio::AudioInput> = make_mic()?;
    let mut injector: Option<lvi_platform_x11::injector::TextInjectorX11> = if inject {
        Some(lvi_platform_x11::injector::TextInjectorX11::new()?)
    } else {
        println!("(--no-inject：注入关闭，草稿仅打印)");
        None
    };

    // ---- 热键（XGrabKey；应用存活期间该组合被独占）----
    use global_hotkey::{GlobalHotKeyManager, GlobalHotKeyEvent, HotKeyState};
    let manager = GlobalHotKeyManager::new()
        .map_err(|e| format!("热键管理器失败（需 X11 会话）: {e}"))?;
    let hk: global_hotkey::hotkey::HotKey = "ctrl+alt+space"
        .parse()
        .map_err(|e| format!("热键解析失败: {e}"))?;
    manager.register(hk).map_err(|e| format!("热键注册失败: {e}"))?;
    println!("全局热键已注册: Ctrl+Alt+Space（按一下开始，再按提交；Ctrl+C 退出）");

    // ---- 通道：热键事件 / 音频分块（crossbeam，支持 select，ADR-004）----
    let (hk_tx, hk_rx) = crossbeam_channel::bounded::<()>(16);
    std::thread::spawn(move || {
        for ev in GlobalHotKeyEvent::receiver() {
            if ev.state() == HotKeyState::Pressed && ev.id() == hk.id() {
                if hk_tx.send(()).is_err() {
                    break;
                }
            }
        }
    });
    let (audio_tx, audio_rx) = crossbeam_channel::bounded::<Vec<f32>>(256);

    // ---- 协调循环：唯一状态拥有者（ADR-004）----
    let mut machine = SessionMachine::new(Mode::Toggle);
    let mut session_audio: Vec<f32> = Vec::new(); // 本轮完整音频（整体优化用）
    println!("就绪。");

    loop {
        crossbeam_channel::select! {
            recv(hk_rx) -> _ => {
                for c in machine.step(InputEvent::HotkeyDown) {
                    match c {
                        Command::StartCapture => {
                            session_audio.clear();
                            mic.start(audio_tx.clone())
                                .map_err(|e| format!("{e}"))?;
                            println!("● 录音中…（再按 Ctrl+Alt+Space 提交）");
                        }
                        Command::StopCapture => {
                            let _ = mic.stop();
                            // 排空残余音频 + VAD 收尾段（不丢最后一句话）
                            while let Ok(chunk) = audio_rx.try_recv() {
                                session_audio.extend_from_slice(&chunk);
                                for seg in vad.push(&chunk) {
                                    recognize_seg(&router, &mut machine, &seg, &mut injector)?;
                                }
                            }
                            for seg in vad.flush() {
                                recognize_seg(&router, &mut machine, &seg, &mut injector)?;
                            }
                            println!("■ 已提交（回车）→ 整体优化中…");
                        }
                        Command::RunOptimization => {
                            let req = TranscribeRequest {
                                samples: session_audio.clone(),
                                context: Some(ContextHint::default()),
                            };
                            let full = router.transcribe(&req).map_err(|e| format!("{e}"))?;
                            let draft = current_draft(&machine);
                            println!("终稿（{:?}）：{}", full.elapsed, full.text);
                            for c2 in machine.step(InputEvent::FinalText { text: full.text.clone() }) {
                                do_inject(&mut injector, &c2)?;
                                if let Command::ReplaceDraft { .. } = c2 {
                                    println!("✓ 已替换上屏");
                                }
                            }
                            let _ = draft;
                        }
                        _ => {}
                    }
                }
            }
            recv(audio_rx) -> msg => {
                if let Ok(chunk) = msg {
                    session_audio.extend_from_slice(&chunk);
                    for seg in vad.push(&chunk) {
                        recognize_seg(&router, &mut machine, &seg, &mut injector)?;
                    }
                }
            }
        }
    }
}

fn recognize_seg(
    router: &AsrRouter,
    machine: &mut SessionMachine,
    seg: &[f32],
    injector: &mut Option<lvi_platform_x11::injector::TextInjectorX11>,
) -> Result<(), String> {
    let req = TranscribeRequest { samples: seg.to_vec(), context: None };
    let Ok(r) = router.transcribe(&req) else { return Ok(()) };
    if r.text.is_empty() {
        return Ok(());
    }
    println!("  草稿+ 「{}」（{:?}）", r.text, r.elapsed);
    for c in machine.step(InputEvent::PartialText { text: r.text }) {
        do_inject(injector, &c)?;
    }
    Ok(())
}

fn do_inject(
    injector: &mut Option<lvi_platform_x11::injector::TextInjectorX11>,
    c: &Command,
) -> Result<(), String> {
    let Some(inj) = injector else { return Ok(()) };
    match c {
        Command::AppendDraft { text } => inj.append_draft(text),
        Command::ReplaceDraft { draft, final_text } => inj.replace_draft(draft, final_text),
        Command::ClearDraft { draft } => inj.clear_draft(draft),
        _ => Ok(()),
    }
}

fn current_draft(machine: &SessionMachine) -> String {
    match machine.state() {
        lvi_core::session::SessionState::Optimizing { draft } => draft.clone(),
        lvi_core::session::SessionState::Recording { draft } => draft.clone(),
        lvi_core::session::SessionState::Idle => String::new(),
    }
}

/// 3 秒采集诊断：验证麦克风→SPSC→转换→交付全链路（ADR-003）。
pub fn mic_test() -> Result<(), String> {
    use std::time::{Duration, Instant};
    let mut mic = make_mic()?;
    let (tx, rx) = crossbeam_channel::bounded::<Vec<f32>>(256);
    mic.start(tx).map_err(|e| format!("{e}"))?;
    println!("采集 3 秒，请对着麦克风说话…");
    let (mut chunks, mut samples, mut peak) = (0u32, 0usize, 0f32);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(chunk) = rx.recv_timeout(Duration::from_millis(200)) {
            chunks += 1;
            samples += chunk.len();
            peak = peak.max(chunk.iter().fold(0f32, |m, &x| m.max(x.abs())));
        }
    }
    let ov = mic.overflow();
    mic.stop().map_err(|e| format!("{e}"))?;
    println!("链路结果：分块 {chunks}，样本 {samples}（16kHz mono），峰值 {peak:.3}，溢出 {ov}");
    if peak < 0.01 {
        println!("⚠ 几乎无信号：请检查麦克风选择/音量（pactl set-source-mute @DEFAULT_SOURCE@ 0）");
    } else {
        println!("✓ 采集链路正常");
    }
    Ok(())
}

#[cfg(feature = "mic")]
fn make_mic() -> Result<Box<dyn lvi_core::audio::AudioInput>, String> {
    let mic = lvi_platform_x11::mic::MicInput::new().map_err(|e| format!("{e}"))?;
    Ok(Box::new(mic))
}

#[cfg(not(feature = "mic"))]
fn make_mic() -> Result<Box<dyn lvi_core::audio::AudioInput>, String> {
    Err(
        "live 模式需要麦克风库采集（cpal，ADR-003/011）。构建方法：\n  \
         sudo apt install -y libasound2-dev pkg-config\n  \
         cargo build --release --features mic"
            .to_string(),
    )
}
