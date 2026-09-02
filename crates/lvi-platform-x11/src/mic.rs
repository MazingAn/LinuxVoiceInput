//! 定位：AudioInput 端口的 libpulse 实现。
//!
//! 功能：48kHz 立体声采集 → 单声道 → 16kHz 重采样 → 1024 样本分块交付；
//! 采集源自动避开 `.monitor` 回环，每次开麦打印实际采集源与决策依据。
//!
//! 设计原则：libpulse 一条实现同时覆盖 PipeWire/PulseAudio 两大生态，
//! `pa_simple` 阻塞读天然无实时回调问题；停止时补交尾窗——协调方在
//! `stop()` 返回后才 drain 通道，话尾不截音。

use libpulse_binding as pulse;
use libpulse_simple_binding as psimple;
use lvi_core::audio::{to_target_mono, AudioError, AudioInput};
use pulse::callbacks::ListResult;
use pulse::mainloop::standard::{IterateResult, Mainloop};
use pulse::operation::State as OpState;
use pulse::sample::Spec;
use pulse::stream::Direction;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// 交付窗口：3072 个 48kHz 样本（64ms）→ 重采样后恰好 1024 个 16kHz 样本。
/// 窗长必须是降采样因子 48000/16000=3 的整数倍：逐窗独立重采样时，非整除窗
/// 会丢余数样本并累积块间相位漂移。
const WINDOW_IN: usize = 3 * 1024;

pub struct MicInput {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    alive: Arc<AtomicBool>,
    /// 指定采集源（环境变量 LVI_PULSE_SOURCE）；None = 自动解析。
    source: Option<String>,
}

impl MicInput {
    pub fn new() -> Result<Self, AudioError> {
        Ok(Self {
            stop: Arc::new(AtomicBool::new(false)),
            handle: None,
            alive: Arc::new(AtomicBool::new(false)),
            source: std::env::var("LVI_PULSE_SOURCE").ok().filter(|s| !s.is_empty()),
        })
    }
}

/// 单次阻塞迭代主循环；错误转采集失败。
fn pump_iterate(ml: &mut Mainloop) -> Result<(), AudioError> {
    if let IterateResult::Err(e) = ml.iterate(true) {
        return Err(AudioError::DeviceUnavailable(format!("mainloop iterate failed: {e:?}")));
    }
    Ok(())
}

/// 解析采集源，返回 (源名, 决策依据)。任何发行版 / 任何麦克风通用：
/// 显式指定 > 系统默认源；默认被切到 `.monitor`（系统输出回环，录到的是
/// 外放而非人声）时，自动改用第一支真实输入源。
fn resolve_source(explicit: Option<&str>) -> Result<(String, &'static str), AudioError> {
    if let Some(name) = explicit {
        return Ok((name.to_string(), "pinned via LVI_PULSE_SOURCE"));
    }
    use pulse::context::{Context, FlagSet};
    use pulse::context::State as CtxState;
    use std::cell::RefCell;
    use std::rc::Rc;

    let err = |m: String| AudioError::DeviceUnavailable(m);
    let mut ml = Mainloop::new().ok_or_else(|| err("failed to create mainloop".into()))?;
    let mut cx = Context::new(&ml, "LinuxVoiceInput-probe")
        .ok_or_else(|| err("failed to create PulseAudio context".into()))?;
    cx.connect(None, FlagSet::NOFLAGS, None)
        .map_err(|e| err(format!("failed to connect to PulseAudio: {e}")))?;
    loop {
        match cx.get_state() {
            CtxState::Ready => break,
            CtxState::Failed | CtxState::Terminated => {
                return Err(err("failed to connect to PulseAudio".into()));
            }
            _ => pump_iterate(&mut ml)?,
        }
    }

    let introspect = cx.introspect();
    let default_src = Rc::new(RefCell::new(None::<String>));
    {
        let cell = Rc::clone(&default_src);
        let o = introspect.get_server_info(move |info| {
            *cell.borrow_mut() =
                info.default_source_name.as_ref().map(|s| s.to_string());
        });
        while o.get_state() == OpState::Running {
            pump_iterate(&mut ml)?;
        }
    }
    let default_name = default_src.borrow().clone().unwrap_or_default();
    if !default_name.is_empty() && !default_name.ends_with(".monitor") {
        return Ok((default_name, "system default"));
    }
    // 默认被切到回环（或缺失）：挑第一支真实输入源
    let first_real = Rc::new(RefCell::new(None::<String>));
    {
        let cell = Rc::clone(&first_real);
        let o = introspect.get_source_info_list(move |info| {
            if let ListResult::Item(info) = info {
                let mut b = cell.borrow_mut();
                if b.is_none() {
                    if let Some(name) = info.name.as_ref() {
                        if !name.ends_with(".monitor") {
                            *b = Some(name.to_string());
                        }
                    }
                }
            }
        });
        while o.get_state() == OpState::Running {
            pump_iterate(&mut ml)?;
        }
    }
    let first = first_real.borrow().clone();
    match first {
        Some(name) if !name.is_empty() => Ok((name, "system default was a loopback monitor, switched to first real input")),
        _ => Ok((default_name, "system default")),
    }
}

impl AudioInput for MicInput {
    fn start(&mut self, tx: crossbeam_channel::Sender<Vec<f32>>) -> Result<(), AudioError> {
        if self.handle.is_some() {
            return Err(AudioError::StreamError("capture already running".into()));
        }
        self.stop.store(false, Ordering::SeqCst);
        let stop = Arc::clone(&self.stop);
        let alive = Arc::clone(&self.alive);
        let source = self.source.clone();

        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), AudioError>>();
        let handle = std::thread::Builder::new()
            .name("lvi-mic".into())
            .spawn(move || {
                // alive 只由线程自身维护：置位/复位都在线程内，任何退出路径都复位。
                alive.store(true, Ordering::SeqCst);
                let (src_name, src_why) = match resolve_source(source.as_deref()) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        alive.store(false, Ordering::SeqCst);
                        return;
                    }
                };
                println!("[mic] source: {src_name} ({src_why})");
                let spec = Spec {
                    format: pulse::sample::Format::S16le,
                    rate: 48_000,
                    channels: 2,
                };
                let attr = pulse::def::BufferAttr {
                    maxlength: u32::MAX,
                    tlength: 0,
                    prebuf: 0,
                    minreq: 0,
                    fragsize: 2048,
                };
                let simple = match psimple::Simple::new(
                    None,
                    "LinuxVoiceInput",
                    Direction::Record,
                    Some(&src_name),
                    "voice input",
                    &spec,
                    None,
                    Some(&attr),
                ) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = ready_tx.send(Err(AudioError::DeviceUnavailable(format!(
                            "libpulse open failed: {e}"
                        ))));
                        alive.store(false, Ordering::SeqCst);
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));

                let mut byte_buf = [0u8; 2048 * 4];
                let mut acc: Vec<f32> = Vec::with_capacity(WINDOW_IN * 2);
                let mut receiver_gone = false;
                while !stop.load(Ordering::SeqCst) {
                    if simple.read(&mut byte_buf).is_err() {
                        eprintln!("lvi-mic: libpulse read failed");
                        break;
                    }
                    for chunk_bytes in byte_buf.chunks_exact(4) {
                        let l = i16::from_le_bytes([chunk_bytes[0], chunk_bytes[1]]);
                        let r = i16::from_le_bytes([chunk_bytes[2], chunk_bytes[3]]);
                        let mono = (l as f32 + r as f32) / 2.0 / 32768.0;
                        acc.push(mono);
                    }
                    while acc.len() >= WINDOW_IN {
                        let window: Vec<f32> = acc.drain(..WINDOW_IN).collect();
                        let out = to_target_mono(&window, 1, 48_000);
                        if tx.send(out).is_err() {
                            receiver_gone = true;
                            break;
                        }
                    }
                    if receiver_gone {
                        break;
                    }
                }
                // 尾窗补交：话音结束时残余不足一窗也要交付，否则最后 ~64ms 被截掉。
                if !receiver_gone && !acc.is_empty() {
                    let out = to_target_mono(&acc, 1, 48_000);
                    let _ = tx.send(out);
                }
                alive.store(false, Ordering::SeqCst);
            })
            .map_err(|e| AudioError::StreamError(format!("{e}")))?;
        self.handle = Some(handle);
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(e),
            Err(timeout) => {
                // 连接超时：置位停止标志，线程打开流后会在循环入口退出，
                // 不会再向通道交付音频；handle 保留给 stop() 以便 join 回收。
                self.stop.store(true, Ordering::SeqCst);
                Err(AudioError::StreamError(format!("{timeout}")))
            }
        }
    }

    fn stop(&mut self) -> Result<(), AudioError> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        self.alive.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn overflow(&self) -> u64 {
        0
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }
}
