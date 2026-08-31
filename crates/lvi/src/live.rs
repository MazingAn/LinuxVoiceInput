//! `lvi live`：真实麦克风 + 全局热键 + 文本注入 + 悬浮窗的可上手测试模式。
//!
//! 架构落位（ADR-003/004/006/011/012）：
//! - 音频：cpal（feature `mic`，RT 回调只写 SPSC 环形缓冲）
//! - 热键：global-hotkey（XGrabKey，Ctrl+Alt+Space，Toggle 语义）
//! - 注入：TextInjectorX11（enigo x11rb；草稿增量按键，提交后退格换终稿）
//! - GUI：egui 悬浮窗只渲染状态快照（UiState），按钮经通道发回协调循环
//! - 双引擎分工：草稿=最快引擎（SenseVoice RTF 0.018），终稿=质量引擎
//!   （Qwen3 + 热词表词表注入）——实时性与准确率各取所长
//!
//! 交互（ADR-012 Toggle）：热键/GUI 按钮开始 → 草稿随强制切段上屏 →
//! 再按提交 → 整体优化 → 替换；GUI ✕ 可取消（清稿）。

use lvi_core::asr::{AsrError, AsrProvider, ContextHint, TranscribeRequest, TranscribeResult};
use lvi_core::session::{Command, InputEvent, Mode, SessionMachine};
use lvi_engine_sherpa::{Qwen3Provider, SenseVoiceProvider, SpeechSegmenter};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

// ---------------------------------------------------------------------------
// UI 状态快照（ADR-004：GUI 只是观察者）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Recording,
    Optimizing,
}

#[derive(Debug, Clone, Default)]
pub struct UiState {
    pub phase: Phase,
    pub draft: String,
    pub hint: String,
    /// 最近音频块峰值（0..1），录音中的电平条。
    pub level: f32,
    pub started_at: Option<Instant>,
}

#[derive(Debug)]
pub enum UiCmd {
    Toggle,
    Cancel,
    Exit,
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

pub fn run(
    engine: &str,
    inject: bool,
    gui: bool,
    hotwords_cli: Option<String>,
) -> Result<(), String> {
    let state = Arc::new(Mutex::new(UiState {
        phase: Phase::Idle,
        hint: "Ctrl+Alt+Space 开始".into(),
        ..Default::default()
    }));
    let (cmd_tx, cmd_rx) = crossbeam_channel::bounded::<UiCmd>(16);
    let (err_tx, err_rx) = std::sync::mpsc::channel::<String>();
    let engine_owned = engine.to_string();

    let st = Arc::clone(&state);
    let coord = std::thread::Builder::new()
        .name("lvi-coord".into())
        .spawn(move || {
            if let Err(e) = coordinate(engine_owned, inject, hotwords_cli, st, cmd_rx) {
                let _ = err_tx.send(e);
            }
        })
        .map_err(|e| format!("线程创建失败: {e}"))?;

    if gui {
        // eframe 占主线程（ADR-006）；GUI 关闭或协调线程出错即收场。
        let gui_err = crate::gui::run_overlay(Arc::clone(&state), cmd_tx);
        let _ = coord.join();
        match gui_err {
            Ok(()) => err_rx.try_recv().map(Err).unwrap_or(Ok(())),
            e => e,
        }
    } else {
        drop(cmd_tx);
        coord
            .join()
            .map_err(|_| "协调线程崩溃".to_string())?;
        err_rx.try_recv().map(Err).unwrap_or(Ok(()))
    }
}

// ---------------------------------------------------------------------------
// 引擎集合：按角色路由（草稿=最快，终稿=最优+热词）
// ---------------------------------------------------------------------------

struct Engines {
    providers: Vec<Box<dyn AsrProvider>>,
}

#[derive(Clone, Copy)]
enum Role {
    /// 草稿：按 typical_rtf 升序选引擎。
    Fast,
    /// 终稿：优先支持热词的引擎（qwen3），失败再退化。
    Quality,
}

fn order_for(providers: &[Box<dyn AsrProvider>], role: Role) -> Vec<&Box<dyn AsrProvider>> {
    let mut order: Vec<&Box<dyn AsrProvider>> = providers.iter().collect();
    match role {
        Role::Fast => order.sort_by_key(|p| (p.descriptor().typical_rtf * 1000.0) as i32),
        Role::Quality => order.sort_by_key(|p| {
            let d = p.descriptor();
            (
                !(d.supports_hotwords && d.id.contains("qwen3")),
                (d.typical_rtf * 1000.0) as i32,
            )
        }),
    }
    order
}

impl Engines {
    fn build(prefer: &str, num_threads: i32) -> Result<Self, String> {
        let mut providers: Vec<Box<dyn AsrProvider>> = Vec::new();
        if prefer != "sensevoice" {
            if let Some(p) = Qwen3Provider::from_default_assets(num_threads) {
                providers.push(Box::new(p));
            }
        }
        if let Some(p) = SenseVoiceProvider::from_default_assets(num_threads) {
            providers.push(Box::new(p));
        }
        if providers.is_empty() && prefer != "sensevoice" {
            if let Some(p) = SenseVoiceProvider::from_default_assets(num_threads) {
                providers.push(Box::new(p));
            }
        }
        if providers.is_empty() {
            return Err("无可用引擎：模型缺失（~/models/linux-voice-input/）".into());
        }
        Ok(Self { providers })
    }

    fn preflight(&self) -> Vec<(String, bool)> {
        self.providers
            .iter()
            .map(|p| (p.descriptor().id.clone(), p.health_check().is_ok()))
            .collect()
    }

    fn transcribe(
        &self,
        role: Role,
        req: &TranscribeRequest,
    ) -> Result<TranscribeResult, AsrError> {
        let mut last: Option<AsrError> = None;
        for p in order_for(&self.providers, role) {
            match p.transcribe(req) {
                Ok(r) => return Ok(r),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or(AsrError::ProviderUnavailable("引擎链为空".into())))
    }
}

/// 热词表：`~/.config/linux-voice-input/hotwords.txt`，每行一个；
/// `--hotwords a,b,c` 可临时覆盖。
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

// ---------------------------------------------------------------------------
// 协调循环（ADR-004：唯一状态拥有者，运行于专属线程）
// ---------------------------------------------------------------------------

fn coordinate(
    engine: String,
    inject: bool,
    hotwords_cli: Option<String>,
    state: Arc<Mutex<UiState>>,
    cmd_rx: crossbeam_channel::Receiver<UiCmd>,
) -> Result<(), String> {
    // 引擎与 VAD 都在本线程创建（sherpa 句柄非 Send）。
    let engines = Engines::build(&engine, 4)?;
    println!("== 冒烟预检 ==");
    for (id, ok) in engines.preflight() {
        println!("  {id}: {}", ok.then(|| "OK").unwrap_or("FAIL"));
    }

    let mut vad = SpeechSegmenter::from_default_assets()
        .ok_or("silero VAD 缺失（~/models/linux-voice-input/silero-vad/）")?;

    let mut mic: Box<dyn lvi_core::audio::AudioInput> = make_mic()?;
    let mut injector = if inject {
        Some(lvi_platform_x11::injector::TextInjectorX11::new()?)
    } else {
        println!("(--no-inject：注入关闭，草稿仅打印与 GUI 显示)");
        None
    };

    let hotwords = load_hotwords(&hotwords_cli);
    if !hotwords.is_empty() {
        println!("热词表已加载 {} 条（终稿阶段注入）", hotwords.len());
    }
    let hint_final = ContextHint { hotwords, paragraph: None };
    let hint_plain = ContextHint::default();

    use global_hotkey::{GlobalHotKeyManager, GlobalHotKeyEvent, HotKeyState};
    let manager = GlobalHotKeyManager::new()
        .map_err(|e| format!("热键管理器失败（需 X11 会话）: {e}"))?;
    let hk: global_hotkey::hotkey::HotKey = "ctrl+alt+space"
        .parse()
        .map_err(|e| format!("热键解析失败: {e}"))?;
    manager.register(hk).map_err(|e| format!("热键注册失败: {e}"))?;
    println!("全局热键已注册: Ctrl+Alt+Space（按一下开始，再按提交；GUI ✕ 可取消）");

    let (hk_tx, hk_rx) = crossbeam_channel::bounded::<()>(16);
    std::thread::spawn(move || {
        for ev in GlobalHotKeyEvent::receiver() {
            if ev.state() == HotKeyState::Pressed && ev.id() == hk.id() && hk_tx.send(()).is_err() {
                break;
            }
        }
    });

    let (audio_tx, audio_rx) = crossbeam_channel::bounded::<Vec<f32>>(256);

    let mut machine = SessionMachine::new(Mode::Toggle);
    let mut session_audio: Vec<f32> = Vec::new();

    loop {
        crossbeam_channel::select! {
            recv(hk_rx) -> _ => {
                handle_cmd(&mut machine, UiCmd::Toggle, &engines, &mut mic, &audio_tx,
                    &audio_rx, &mut vad, &mut session_audio, injector.as_mut(),
                    &hint_final, &hint_plain, &state)?;
            }
            recv(cmd_rx) -> msg => match msg {
                Ok(cmd) => {
                    if let UiCmd::Exit = cmd {
                        let _ = mic.stop();
                        return Ok(());
                    }
                    handle_cmd(&mut machine, cmd, &engines, &mut mic, &audio_tx,
                        &audio_rx, &mut vad, &mut session_audio, injector.as_mut(),
                        &hint_final, &hint_plain, &state)?;
                }
                Err(_) => {
                    let _ = mic.stop();
                    return Ok(());
                }
            },
            recv(audio_rx) -> msg => {
                if let Ok(chunk) = msg {
                    let level = chunk.iter().fold(0f32, |m, &x| m.max(x.abs()));
                    state.lock().unwrap().level = level;
                    session_audio.extend_from_slice(&chunk);
                    for seg in vad.push(&chunk) {
                        recognize_seg(&engines, &mut machine, seg, injector.as_mut(),
                            &hint_plain, &state)?;
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_cmd(
    machine: &mut SessionMachine,
    cmd: UiCmd,
    engines: &Engines,
    mic: &mut Box<dyn lvi_core::audio::AudioInput>,
    audio_tx: &crossbeam_channel::Sender<Vec<f32>>,
    audio_rx: &crossbeam_channel::Receiver<Vec<f32>>,
    vad: &mut SpeechSegmenter,
    session_audio: &mut Vec<f32>,
    mut injector: Option<&mut lvi_platform_x11::injector::TextInjectorX11>,
    hint_final: &ContextHint,
    hint_plain: &ContextHint,
    state: &Arc<Mutex<UiState>>,
) -> Result<(), String> {
    let input = match cmd {
        UiCmd::Toggle => InputEvent::HotkeyDown,
        UiCmd::Cancel => InputEvent::Cancel,
        UiCmd::Exit => return Ok(()),
    };
    for c in machine.step(input) {
        match c {
            Command::StartCapture => {
                session_audio.clear();
                mic.start(audio_tx.clone()).map_err(|e| format!("{e}"))?;
                {
                    let mut u = state.lock().unwrap();
                    u.phase = Phase::Recording;
                    u.draft.clear();
                    u.started_at = Some(Instant::now());
                    u.hint = "录音中…（再按热键提交，✕ 取消）".into();
                }
                println!("● 录音中…");
            }
            Command::StopCapture => {
                let _ = mic.stop();
                while let Ok(chunk) = audio_rx.try_recv() {
                    session_audio.extend_from_slice(&chunk);
                    for seg in vad.push(&chunk) {
                        recognize_seg(engines, machine, seg, injector.as_mut().map(|r| &mut **r), hint_plain, state)?;
                    }
                }
                for seg in vad.flush() {
                    recognize_seg(engines, machine, seg, injector.as_mut().map(|r| &mut **r), hint_plain, state)?;
                }
                {
                    let mut u = state.lock().unwrap();
                    u.phase = Phase::Optimizing;
                    u.hint = "整体优化中…".into();
                }
                println!("■ 已提交 → 整体优化中…");
            }
            Command::RunOptimization => {
                let req = TranscribeRequest {
                    samples: session_audio.clone(),
                    context: Some(hint_final.clone()),
                };
                let full = engines
                    .transcribe(Role::Quality, &req)
                    .map_err(|e| format!("{e}"))?;
                println!("终稿：{}", full.text);
                let draft = current_draft(machine);
                for c2 in machine.step(InputEvent::FinalText { text: full.text.clone() }) {
                    if let Command::ReplaceDraft { .. } = c2 {
                        if let Some(inj) = injector.as_mut().map(|r| &mut **r) {
                            inj.replace_draft(&draft, &full.text)?;
                        }
                        let mut u = state.lock().unwrap();
                        u.phase = Phase::Idle;
                        u.draft = full.text.clone();
                        u.hint = format!("✓ 上屏（编辑距离 {}）", edit_distance(&draft, &full.text));
                        u.started_at = None;
                        println!("✓ 已替换上屏（编辑距离 {}）", edit_distance(&draft, &full.text));
                    }
                }
            }
            Command::AppendDraft { text } => {
                if let Some(inj) = injector.as_mut().map(|r| &mut **r) {
                    inj.append_draft(&text)?;
                }
                state.lock().unwrap().draft.push_str(&text);
            }
            Command::ClearDraft { draft } => {
                if let Some(inj) = injector.as_mut().map(|r| &mut **r) {
                    inj.clear_draft(&draft)?;
                }
                let mut u = state.lock().unwrap();
                u.phase = Phase::Idle;
                u.draft.clear();
                u.hint = "已取消".into();
                u.started_at = None;
                println!("✕ 已取消并清稿");
            }
            Command::ReplaceDraft { .. } => unreachable!("ReplaceDraft 在 RunOptimization 内处理"),
        }
    }
    Ok(())
}

fn recognize_seg(
    engines: &Engines,
    machine: &mut SessionMachine,
    seg: Vec<f32>,
    mut injector: Option<&mut lvi_platform_x11::injector::TextInjectorX11>,
    hint: &ContextHint,
    state: &Arc<Mutex<UiState>>,
) -> Result<(), String> {
    let req = TranscribeRequest {
        samples: seg,
        context: Some(hint.clone()),
    };
    let Ok(r) = engines.transcribe(Role::Fast, &req) else {
        return Ok(());
    };
    if r.text.is_empty() {
        return Ok(());
    }
    println!("  草稿+ 「{}」（{:?}）", r.text, r.elapsed);
    for c in machine.step(InputEvent::PartialText { text: r.text }) {
        if let Command::AppendDraft { text } = &c {
            if let Some(inj) = injector.as_mut().map(|r| &mut **r) {
                inj.append_draft(text)?;
            }
            let t = text.clone();
            state.lock().unwrap().draft.push_str(&t);
        }
    }
    Ok(())
}

fn current_draft(machine: &SessionMachine) -> String {
    match machine.state() {
        lvi_core::session::SessionState::Optimizing { draft }
        | lvi_core::session::SessionState::Recording { draft } => draft.clone(),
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
        println!("⚠ 几乎无信号：请检查麦克风选择/静音");
    } else {
        println!("✓ 采集链路正常");
    }
    Ok(())
}

fn make_mic() -> Result<Box<dyn lvi_core::audio::AudioInput>, String> {
    mic_impl()
}

#[cfg(feature = "mic")]
fn mic_impl() -> Result<Box<dyn lvi_core::audio::AudioInput>, String> {
    let mic = lvi_platform_x11::mic::MicInput::new().map_err(|e| format!("{e}"))?;
    Ok(Box::new(mic))
}

#[cfg(not(feature = "mic"))]
fn mic_impl() -> Result<Box<dyn lvi_core::audio::AudioInput>, String> {
    Err(
        "live 模式需要麦克风库采集（cpal，ADR-003/011）。构建方法：\n  \
         sudo apt install -y libasound2-dev pkg-config\n  \
         cargo build --release --features mic"
            .to_string(),
    )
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
