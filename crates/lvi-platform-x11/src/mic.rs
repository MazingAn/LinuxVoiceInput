//! 麦克风采集（ADR-014：libpulse 路线）。
//!
//! 路线决策：本会话为 PipeWire，其对外稳定接口是 PulseAudio 兼容 API——
//! 系统内所有可靠的录音工具（parec 等）都走 libpulse 客户端路线，实测
//! 每次成功；cpal/ALSA 直连在 K66 上间歇性全零/挂起，已弃用。
//!
//! 模型：`pa_simple` 阻塞读（无 RT 回调）；读取线程内完成采集→单声道→
//! 16kHz 重采样→分块交付。停止：置位标志，读取返回后线程自行退出并关闭流。

use libpulse_binding as pulse;
use libpulse_simple_binding as psimple;
use lvi_core::audio::{to_target_mono, AudioError, AudioInput};
use pulse::sample::Spec;
use pulse::stream::Direction;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub struct MicInput {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    alive: Arc<AtomicBool>,
}

impl MicInput {
    pub fn new() -> Result<Self, AudioError> {
        Ok(Self {
            stop: Arc::new(AtomicBool::new(false)),
            handle: None,
            alive: Arc::new(AtomicBool::new(false)),
        })
    }

    /// 采集线程是否存活。
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }
}

impl AudioInput for MicInput {
    fn start(&mut self, tx: crossbeam_channel::Sender<Vec<f32>>) -> Result<(), AudioError> {
        if self.handle.is_some() {
            return Err(AudioError::StreamError("采集已在运行".into()));
        }
        self.stop.store(false, Ordering::SeqCst);
        self.alive.store(true, Ordering::SeqCst);
        let stop = Arc::clone(&self.stop);
        let alive = Arc::clone(&self.alive);

        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), AudioError>>();
        let handle = std::thread::Builder::new()
            .name("lvi-mic".into())
            .spawn(move || {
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
                    None,
                    "语音输入",
                    &spec,
                    None,
                    Some(&attr),
                ) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = ready_tx.send(Err(AudioError::DeviceUnavailable(format!(
                            "libpulse 打开失败: {e}"
                        ))));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));

                let mut byte_buf = [0u8; 2048 * 4];
                let mut acc: Vec<f32> = Vec::with_capacity(4096);
                while !stop.load(Ordering::SeqCst) {
                    if simple.read(&mut byte_buf).is_err() {
                        eprintln!("lvi-mic: libpulse 读取失败");
                        break;
                    }
                    for chunk_bytes in byte_buf.chunks_exact(4) {
                        let l = i16::from_le_bytes([chunk_bytes[0], chunk_bytes[1]]);
                        let r = i16::from_le_bytes([chunk_bytes[2], chunk_bytes[3]]);
                        let mono = (l as f32 + r as f32) / 2.0 / 32768.0;
                        acc.push(mono);
                    }
                    while acc.len() >= 4096 {
                        let window: Vec<f32> = acc.drain(..4096).collect();
                        let out = to_target_mono(&window, 1, 48_000);
                        if tx.send(out).is_err() {
                            return;
                        }
                    }
                }
                alive.store(false, Ordering::SeqCst);
            })
            .map_err(|e| AudioError::StreamError(format!("{e}")))?;
        self.handle = Some(handle);
        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|e| AudioError::StreamError(format!("{e}")))?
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
}
