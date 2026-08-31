//! cpal 麦克风采集适配（ADR-003 / ADR-011 AudioInput 端口的库实现）。
//!
//! 线程结构（ADR-003 铁律）：
//! - cpal RT 回调线程：只把样本推进无锁 SPSC 环形缓冲（rtrb），
//!   不分配 / 不加锁 / 无系统调用；环形满时丢弃最新样本并计数（可观测）。
//! - 消费线程（与流同线程）：环形缓冲排空 → 混音/线性重采样到 16kHz mono →
//!   分块经 mpsc 交付。所有分配与转换都在这里，不在 RT 路径。
//!
//! 构建要求：libasound2-dev + pkg-config
//! （`sudo apt install -y libasound2-dev pkg-config`，随后 `--features mic`）。

use lvi_core::audio::{to_target_mono, AudioError, AudioInput, OverflowCounter};
use rtrb::RingBuffer;
use std::sync::atomic::{AtomicBool, Ordering};
use crossbeam_channel::Sender;
use std::sync::Arc;
use std::time::Duration;

const RING_CAP: usize = 1 << 14; // 16384 样本 ≈ 回调周期 1024 帧 × 16 倍余量
const NATIVE_CHUNK: usize = 4096; // 原生率下攒够再转换，减少分块边界插值误差

pub struct MicInput {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    overflow: OverflowCounter,
}

impl MicInput {
    pub fn new() -> Result<Self, AudioError> {
        Ok(Self {
            stop: Arc::new(AtomicBool::new(false)),
            handle: None,
            overflow: OverflowCounter::new(),
        })
    }
}

impl AudioInput for MicInput {
    fn start(&mut self, tx: Sender<Vec<f32>>) -> Result<(), AudioError> {
        if self.handle.is_some() {
            return Err(AudioError::StreamError("流已在运行".into()));
        }
        self.stop.store(false, Ordering::SeqCst);

        // (start_report) 消费线程先把启动结果回传给 start()。
        let (started_tx, started_rx) = std::sync::mpsc::channel::<Result<(), AudioError>>();
        let stop = Arc::clone(&self.stop);
        let overflow_rt = OverflowCounter(self.overflow.0.clone());

        let handle = std::thread::Builder::new()
            .name("lvi-mic".into())
            .spawn(move || {
                let _ = run_stream(&tx, &stop, &overflow_rt, &started_tx);
            })
            .map_err(|e| AudioError::StreamError(format!("线程创建失败: {e}")))?;
        self.handle = Some(handle);

        started_rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| AudioError::StreamError("流启动超时".into()))?
    }

    fn stop(&mut self) -> Result<(), AudioError> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        Ok(())
    }

    fn overflow(&self) -> u64 {
        self.overflow.get()
    }
}

/// 在专属线程内：构流 → 消费环形缓冲 → 转换交付。流的生命周期 = 本线程。
fn run_stream(
    tx: &Sender<Vec<f32>>,
    stop: &AtomicBool,
    overflow: &OverflowCounter,
    started: &std::sync::mpsc::Sender<Result<(), AudioError>>,
) {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    let fail = |e: AudioError| {
        let _ = started.send(Err(clone_err(&e)));
    };

    let host = cpal::default_host();
    let Some(device) = host.default_input_device() else {
        return fail(AudioError::DeviceUnavailable("无默认输入设备".into()));
    };
    let Ok(supported) = device.default_input_config() else {
        return fail(AudioError::DeviceUnavailable("无法读取输入配置".into()));
    };
    let (sr, channels) = (supported.sample_rate().0, supported.channels());
    let stream_config: cpal::StreamConfig = supported.clone().into();

    let (mut producer, mut consumer) = RingBuffer::<f32>::new(RING_CAP);
    let ov = OverflowCounter(overflow.0.clone());
    let err_fn = move |e| eprintln!("cpal 流错误: {e}");

    let stream_result = match supported.sample_format() {
        cpal::SampleFormat::F32 => {
            device.build_input_stream(
                &stream_config,
                move |data: &[f32], _| {
                    for &s in data {
                        if producer.push(s).is_err() {
                            ov.bump(); // 满：丢最新（ADR-003 溢出策略）
                        }
                    }
                },
                err_fn,
                None,
            )
        }
        cpal::SampleFormat::I16 => {
            device.build_input_stream(
                &stream_config,
                move |data: &[i16], _| {
                    for &x in data {
                        if producer.push(x as f32 / 32768.0).is_err() {
                            ov.bump();
                        }
                    }
                },
                err_fn,
                None,
            )
        }
        other => {
            return fail(AudioError::DeviceUnavailable(format!(
                "不支持的采样格式 {other:?}"
            )))
        }
    };

    let stream = match stream_result {
        Ok(s) => s,
        Err(e) => return fail(AudioError::DeviceUnavailable(format!("建流失败: {e}"))),
    };
    if let Err(e) = stream.play() {
        return fail(AudioError::StreamError(format!("播放失败: {e}")));
    }
    let _ = started.send(Ok(()));

    // 消费循环：排空环形缓冲 → 转换 → 分块交付（非 RT 路径，允许分配）。
    let mut native: Vec<f32> = Vec::with_capacity(NATIVE_CHUNK * 2);
    while !stop.load(Ordering::SeqCst) {
        let mut popped = false;
        while let Ok(s) = consumer.pop() {
            popped = true;
            native.push(s);
            if native.len() >= NATIVE_CHUNK {
                flush_chunk(&mut native, tx, channels, sr);
            }
        }
        if !popped {
            std::thread::sleep(Duration::from_millis(8));
        }
    }
    flush_chunk(&mut native, tx, channels, sr); // 收尾残余
    drop(stream);
}

fn flush_chunk(native: &mut Vec<f32>, tx: &Sender<Vec<f32>>, channels: u16, sr: u32) {
    if native.is_empty() {
        return;
    }
    let out = to_target_mono(native, channels, sr);
    native.clear();
    // 接收端退出时 send 失败属正常收尾，忽略。
    let _ = tx.send(out);
}

fn clone_err(e: &AudioError) -> AudioError {
    match e {
        AudioError::DeviceUnavailable(s) => AudioError::DeviceUnavailable(s.clone()),
        AudioError::StreamError(s) => AudioError::StreamError(s.clone()),
    }
}
