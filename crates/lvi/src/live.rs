//! 定位：过渡形态的独立听写（无输入法框架环境 / 诊断用；主形态是 `lvi serve`）。
//!
//! 功能：热键开关会话、VAD 分段草稿、终稿替换、剪贴板注入；`mic-test`
//! 采集诊断也在此实现。
//!
//! 设计原则：识别全部异步化——草稿/终稿各占专属线程，协调循环只收发
//! 事件，永不被推理阻塞；注入初始化限时降级，不拖死启动。

use lvi_core::asr::{AsrProvider, ContextHint, TranscribeRequest};
use lvi_core::session::{Command, InputEvent, Mode, SessionMachine};
use lvi_engine_sherpa::{Qwen3Provider, SenseVoiceProvider, SpeechSegmenter};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// UI 状态快照（GUI 只是观察者）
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
    /// 最近音频块峰值（0..1）。
    pub level: f32,
    pub started_at: Option<Instant>,
}

#[derive(Debug)]
pub enum UiCmd {
    Toggle,
}

// ---------------------------------------------------------------------------
// 异步识别引擎：专属线程 + 请求/结果通道（推理离协调线程）
// ---------------------------------------------------------------------------

pub(crate) struct AsyncEngine {
    pub(crate) req_tx: crossbeam_channel::Sender<(u64, Vec<f32>, ContextHint)>,
    pub(crate) res_rx: crossbeam_channel::Receiver<(u64, String, Duration)>,
}

impl AsyncEngine {
    /// `build` 在新线程内执行（sherpa 句柄非 Send，必须原地构建）。
    pub(crate) fn spawn(
        tag: &'static str,
        build: impl FnOnce() -> Result<Box<dyn AsrProvider>, String> + Send + 'static,
    ) -> Result<Self, String> {
        let (req_tx, req_rx) = crossbeam_channel::unbounded::<(u64, Vec<f32>, ContextHint)>();
        let (res_tx, res_rx) = crossbeam_channel::unbounded::<(u64, String, Duration)>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        std::thread::Builder::new()
            .name(format!("lvi-engine-{tag}"))
            .spawn(move || {
                let provider = match build() {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));
                for (id, samples, hint) in req_rx.iter() {
                    // 协议不变量：每请求必回包（失败回空文本），否则收割方会死等。
                    let out = match provider
                        .transcribe(&TranscribeRequest { samples, context: Some(hint) })
                    {
                        Ok(r) => (id, r.text, r.elapsed),
                        Err(e) => {
                            eprintln!("engine-{tag} transcribe failed: {e}");
                            (id, String::new(), std::time::Duration::ZERO)
                        }
                    };
                    if res_tx.send(out).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| format!("thread spawn failed: {e}"))?;
        ready_rx
            .recv_timeout(Duration::from_secs(15))
            .map_err(|_| format!("engine-{tag} load timeout"))??;
        Ok(Self { req_tx, res_rx })
    }

    pub(crate) fn submit(&self, id: u64, samples: Vec<f32>, hint: &ContextHint) {
        let _ = self.req_tx.send((id, samples, hint.clone()));
    }

}

pub(crate) fn build_draft() -> Result<Box<dyn AsrProvider>, String> {
    if let Some(p) = SenseVoiceProvider::from_default_assets(4) {
        return Ok(Box::new(p));
    }
    Ok(Box::new(Qwen3Provider::from_default_assets(4).ok_or("no draft engine available")?))
}

/// 终稿引擎按 `--engine` 选择优先级；首选缺失时自动降级到另一个。
pub(crate) fn build_final(engine: &str) -> Result<Box<dyn AsrProvider>, String> {
    fn qwen3(t: i32) -> Option<Box<dyn AsrProvider>> {
        Qwen3Provider::from_default_assets(t).map(|p| Box::new(p) as _)
    }
    fn sensevoice(t: i32) -> Option<Box<dyn AsrProvider>> {
        SenseVoiceProvider::from_default_assets(t).map(|p| Box::new(p) as _)
    }
    let (first, second): (
        fn(i32) -> Option<Box<dyn AsrProvider>>,
        fn(i32) -> Option<Box<dyn AsrProvider>>,
    ) = if engine == "sensevoice" {
        (sensevoice, qwen3)
    } else {
        (qwen3, sensevoice)
    };
    first(4).or_else(|| second(4)).ok_or_else(|| "no final engine available".to_string())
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
// 入口
// ---------------------------------------------------------------------------

pub fn run(
    engine: &str,
    inject: bool,
    gui: bool,
    hotwords_cli: Option<String>,
    hotkey_combo: &str,
) -> Result<(), String> {
    if engine == "sensevoice" {
        println!("(note: drafts always use the fastest engine; --engine selects the final engine)");
    }
    let state = Arc::new(Mutex::new(UiState {
        phase: Phase::Idle,
        hint: "Ctrl+Alt+Space to start".into(),
        ..Default::default()
    }));
    let (cmd_tx, cmd_rx) = crossbeam_channel::bounded::<UiCmd>(16);
    let (err_tx, err_rx) = std::sync::mpsc::channel::<String>();

    let st = Arc::clone(&state);
    let eng = engine.to_string();
    let hk = hotkey_combo.to_string();
    let coord = std::thread::Builder::new()
        .name("lvi-coord".into())
        .spawn(move || {
            if let Err(e) = coordinate(&eng, inject, hotwords_cli, &hk, st, cmd_rx) {
                let _ = err_tx.send(e);
            }
        })
        .map_err(|e| format!("thread spawn failed: {e}"))?;

    let _ = gui;
    // cmd_tx 必须存活：它是 select! 里 cmd_rx 臂的发送端，
    // 提前 drop 会让协调循环首轮即认为通道断开而直接退出
    let _cmd_tx_keepalive = cmd_tx;
    coord.join().map_err(|_| "coordinator thread crashed".to_string())?;
    err_rx.try_recv().map(Err).unwrap_or(Ok(()))
}

// ---------------------------------------------------------------------------
// 注入 actor：专属线程持有 enigo（非 Send），初始化超时即降级为仅打印
// （实测 enigo 初始化可能永久阻塞在 X11 应答上，不能拖死启动）
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum InjCmd {
    Append(String),
    Replace(String, String),
    Clear(String),
}

struct InjectorActor {
    cmd_tx: crossbeam_channel::Sender<InjCmd>,
}

impl InjectorActor {
    fn spawn_with_timeout(timeout: Duration) -> Option<Self> {
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded::<InjCmd>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let spawned = std::thread::Builder::new()
            .name("lvi-inject".into())
            .spawn(move || {
                let mut inj = match lvi_platform_x11::injector::TextInjectorX11::new() {
                    Ok(i) => i,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));
                for cmd in cmd_rx.iter() {
                    if std::env::var("LVI_DEBUG").is_ok() {
                        eprintln!("[inject] {cmd:?}");
                    }
                    let r = match cmd {
                        InjCmd::Append(t) => inj.append_draft(&t),
                        InjCmd::Replace(d, f) => inj.replace_draft(&d, &f),
                        InjCmd::Clear(d) => inj.clear_draft(&d),
                    };
                    if let Err(e) = r {
                        eprintln!("inject failed: {e}");
                    }
                }
            });
        if spawned.is_err() {
            return None;
        }
        match ready_rx.recv_timeout(timeout) {
            Ok(Ok(())) => Some(Self { cmd_tx }),
            Ok(Err(e)) => {
                println!("injector unavailable: {e} (print-only drafts this session)");
                None
            }
            Err(_) => {
                println!("injector init timed out ({timeout:?}), print-only mode");
                None
            }
        }
    }

    fn send(&self, cmd: InjCmd) {
        let _ = self.cmd_tx.send(cmd);
    }
}

// ---------------------------------------------------------------------------
// 协调循环（唯一状态拥有者，运行于专属线程，永不被推理阻塞）
// ---------------------------------------------------------------------------

// 会话内请求 id：草稿段从 0 递增；终稿固定 u64::MAX。
const FINAL_ID: u64 = u64::MAX;

fn coordinate(
    engine: &str,
    inject: bool,
    hotwords_cli: Option<String>,
    hotkey_combo: &str,
    state: Arc<Mutex<UiState>>,
    cmd_rx: crossbeam_channel::Receiver<UiCmd>,
) -> Result<(), String> {
    // 引擎线程各自构建（sherpa 句柄非 Send）。
    let draft = AsyncEngine::spawn("draft", build_draft)?;
    let final_engine = engine.to_string();
    let final_eng = AsyncEngine::spawn("final", move || build_final(&final_engine))?;
    println!("engines ready: draft=fastest, final={engine}");
    println!("== smoke probe ==");
    let probes: [(&str, &AsyncEngine); 2] = [("draft", &draft), ("final", &final_eng)];
    for (name, e) in probes {
        e.submit(FINAL_ID.wrapping_add(1), vec![0.0; 16_000], &ContextHint::default());
        let ok = e
            .res_rx
            .recv_timeout(Duration::from_secs(30))
            .is_ok();
        println!("  {name}: {}", ok.then(|| "OK").unwrap_or("FAIL"));
    }

    println!("[init] loading VAD…");
    let mut vad = SpeechSegmenter::from_default_assets()
        .ok_or("silero VAD missing (~/models/linux-voice-input/silero-vad/)")?;

    println!("[init] initializing microphone…");
    let mut mic: Box<dyn lvi_core::audio::AudioInput> = make_mic()?;
    let injector = if inject {
        println!("[init] initializing injector (5s timeout, falls back to print-only)");
        InjectorActor::spawn_with_timeout(Duration::from_secs(5))
    } else {
        println!("(--no-inject: injection disabled, drafts print only)");
        None
    };

    let hotwords = load_hotwords(&hotwords_cli);
    if !hotwords.is_empty() {
        println!("loaded {} hotwords (injected at final stage)", hotwords.len());
    }
    let hint_final = ContextHint { hotwords, paragraph: None };
    let hint_plain = ContextHint::default();
    let mut post_rules = lvi_core::post::default_rules();
    let user_rules_path = PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join(".config/linux-voice-input/post-rules.toml");
    let user_rules = lvi_core::post::load_user_rules(&user_rules_path);
    if !user_rules.is_empty() {
        println!("loaded {} user post-rules (precede defaults)", user_rules.len());
        let mut all = user_rules;
        all.extend(post_rules);
        post_rules = all;
    }

    println!("[init] registering global hotkey…");
    use global_hotkey::{GlobalHotKeyManager, GlobalHotKeyEvent, HotKeyState};
    let manager = GlobalHotKeyManager::new()
        .map_err(|e| format!("hotkey manager failed (X11 required): {e}"))?;
    let hk: global_hotkey::hotkey::HotKey = hotkey_combo
        .parse()
        .map_err(|e| format!("invalid hotkey '{hotkey_combo}': {e}"))?;
    manager.register(hk).map_err(|e| format!("hotkey register failed: {e}"))?;
    println!("global hotkey registered: {hotkey_combo} (press to start, again to commit)");

    let (hk_tx, hk_rx) = crossbeam_channel::bounded::<()>(16);
    std::thread::spawn(move || {
        for ev in GlobalHotKeyEvent::receiver() {
            if ev.state() == HotKeyState::Pressed && ev.id() == hk.id() && hk_tx.send(()).is_err() {
                break;
            }
        }
    });

    let (audio_tx, audio_rx) = crossbeam_channel::bounded::<Vec<f32>>(1024);

    let mut machine = SessionMachine::new(Mode::Toggle);
    let mut session_audio: Vec<f32> = Vec::new();
    let mut seg_submitted: u64 = 0;
    let mut seg_received: u64 = 0;

    loop {
        crossbeam_channel::select! {
            recv(hk_rx) -> _ => {
                handle_cmd(&mut machine, UiCmd::Toggle, &draft, &final_eng, &mut mic,
                    &audio_tx, &audio_rx, &mut vad, &mut session_audio, &mut seg_submitted,
                    &mut seg_received, injector.as_ref(), &hint_final, &hint_plain, &state)?;
            }
            recv(cmd_rx) -> msg => match msg {
                Ok(cmd) => {
                    handle_cmd(&mut machine, cmd, &draft, &final_eng, &mut mic,
                        &audio_tx, &audio_rx, &mut vad, &mut session_audio, &mut seg_submitted,
                        &mut seg_received, injector.as_ref(), &hint_final, &hint_plain,
                        &state)?;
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
                        draft.submit(seg_submitted, seg, &hint_plain);
                        seg_submitted += 1;
                    }
                }
            }
            recv(draft.res_rx) -> msg => {
                seg_received += 1;
                if let Ok((_id, text, elapsed)) = msg {
                    if !text.is_empty() {
                        println!("  draft: \"{text}\" ({elapsed:?})");
                        for c in machine.step(InputEvent::PartialText { text: text.clone() }) {
                            if let Command::AppendDraft { text } = c {
                                if let Some(inj) = injector.as_ref() {
                                    inj.send(InjCmd::Append(text.clone()));
                                }
                                state.lock().unwrap().draft.push_str(&text);
                            }
                        }
                    }
                }
            }
            recv(final_eng.res_rx) -> msg => {
                if let Ok((id, text, elapsed)) = msg {
                    if id == FINAL_ID {
                        // 口头标点/指令后处理（竞品调研：中文听写标配）
                        let text = lvi_core::post::apply(&text, &post_rules);
                        let draft_text = current_draft(&machine);
                        // 防幻觉护栏（Seed-ASR"上下文只加偏置"原则的落地）：
                        // 终稿异常缩短（< 草稿一半）是 LLM 解码幻觉的典型特征，
                        // 此时回退采用草稿——宁要粗糙的真话，不要漂亮的胡说。
                        let final_text =
                            if !draft_text.is_empty() && text.chars().count() * 2 < draft_text.chars().count() {
                                println!("warning: final much shorter than draft ({text:?}), using draft");
                                draft_text.clone()
                            } else {
                                text.clone()
                            };
                        println!("final ({elapsed:?}): {final_text}");
                        for c in machine.step(InputEvent::FinalText { text: final_text.clone() }) {
                            if let Command::ReplaceDraft { .. } = c {
                                if let Some(inj) = injector.as_ref() {
                                    inj.send(InjCmd::Replace(draft_text.clone(), final_text.clone()));
                                }
                                let mut u = state.lock().unwrap();
                                u.phase = Phase::Idle;
                                u.draft = final_text.clone();
                                u.hint = format!("✓ committed (edit distance {})", edit_distance(&draft_text, &final_text));
                                u.started_at = None;
                                println!("✓ replaced");
                            }
                        }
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
    draft: &AsyncEngine,
    final_eng: &AsyncEngine,
    mic: &mut Box<dyn lvi_core::audio::AudioInput>,
    audio_tx: &crossbeam_channel::Sender<Vec<f32>>,
    audio_rx: &crossbeam_channel::Receiver<Vec<f32>>,
    vad: &mut SpeechSegmenter,
    session_audio: &mut Vec<f32>,
    seg_id: &mut u64,
    seg_received: &mut u64,
    injector: Option<&InjectorActor>,
    hint_final: &ContextHint,
    hint_plain: &ContextHint,
    state: &Arc<Mutex<UiState>>,
) -> Result<(), String> {
    let input = match cmd {
        UiCmd::Toggle => InputEvent::HotkeyDown,
    };
    for c in machine.step(input) {
        match c {
            Command::StartCapture => {
                session_audio.clear();
                mic.start(audio_tx.clone()).map_err(|e| format!("{e}"))?;
                let mut u = state.lock().unwrap();
                u.phase = Phase::Recording;
                u.draft.clear();
                u.level = 0.0;
                u.started_at = Some(Instant::now());
                u.hint = "Recording… hotkey to commit, X to cancel".into();
                println!("[rec] recording… drafts stream as segments arrive");
            }
            Command::StopCapture => {
                let _ = mic.stop();
                while let Ok(chunk) = audio_rx.try_recv() {
                    session_audio.extend_from_slice(&chunk);
                    for seg in vad.push(&chunk) {
                        draft.submit(*seg_id, seg, hint_plain);
                        *seg_id += 1;
                    }
                }
                for seg in vad.flush() {
                    draft.submit(*seg_id, seg, hint_plain);
                    *seg_id += 1;
                }
                // 时序保障：终稿前收割全部在途草稿（退格数依赖草稿计数）
                while seg_received < seg_id {
                    if let Ok((_id, text, elapsed)) = draft.res_rx.recv_timeout(Duration::from_secs(30)) {
                        *seg_received += 1;
                        if !text.is_empty() {
                            println!("  draft: \"{text}\" ({elapsed:?})");
                            for c in machine.step(InputEvent::PartialText { text: text.clone() }) {
                                if let Command::AppendDraft { text } = c {
                                    if let Some(inj) = injector {
                                        inj.send(InjCmd::Append(text.clone()));
                                    }
                                    state.lock().unwrap().draft.push_str(&text);
                                }
                            }
                        }
                    }
                }
                // 终稿请求（全音频 + 热词）
                let req_audio = std::mem::take(session_audio);
                final_eng.submit(FINAL_ID, req_audio, hint_final);
                {
                    let mut u = state.lock().unwrap();
                    u.hint = "polishing… (punctuation cleanup)".into();
                }
                {
                    let mut u = state.lock().unwrap();
                    u.phase = Phase::Optimizing;
                    u.hint = "optimizing…".into();
                }
                println!("[final] submitted → polishing (late drafts may arrive; final wins)");
            }
            Command::AppendDraft { .. } | Command::ReplaceDraft { .. } => {
                unreachable!("handled via result event paths")
            }
            Command::ClearDraft { draft } => {
                if let Some(inj) = injector {
                    inj.send(InjCmd::Clear(draft.clone()));
                }
                let mut u = state.lock().unwrap();
                u.phase = Phase::Idle;
                u.draft.clear();
                u.hint = "cancelled".into();
                u.started_at = None;
                println!("[cancel] cancelled, draft cleared");
            }
            Command::RunOptimization => {
                // 终稿请求已在 StopCapture 时经异步终稿线程提交；此命令为
                // 状态机兼容保留，此处无事可做。
            }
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

/// 3 秒采集诊断：验证麦克风→转换→交付全链路。
pub fn mic_test() -> Result<(), String> {
    use std::time::{Duration, Instant};
    let mut mic = make_mic()?;
    let (tx, rx) = crossbeam_channel::bounded::<Vec<f32>>(256);
    mic.start(tx).map_err(|e| format!("{e}"))?;
    println!("capturing 3 seconds — please speak…");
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
    println!("chain: chunks {chunks}, samples {samples} (16kHz mono), peak {peak:.3}, overflow {ov}");
    if peak < 0.01 {
        println!("warning: almost no signal — check mic selection/mute");
    } else {
        println!("✓ capture chain OK");
    }
    Ok(())
}

pub(crate) fn make_mic() -> Result<Box<dyn lvi_core::audio::AudioInput>, String> {
    mic_impl()
}

#[cfg(feature = "mic")]
fn mic_impl() -> Result<Box<dyn lvi_core::audio::AudioInput>, String> {
    let mic = lvi_platform_x11::mic::MicInput::new().map_err(|e| format!("{e}"))?;
    Ok(Box::new(mic))
}

/// mic-test 显示的峰值已含增益（增益在采集适配层应用）

#[cfg(not(feature = "mic"))]
fn mic_impl() -> Result<Box<dyn lvi_core::audio::AudioInput>, String> {
    Err(
        "live mode requires the mic feature (libpulse). build:\n  \
         sudo apt install -y libpulse-dev pkg-config\n  \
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
