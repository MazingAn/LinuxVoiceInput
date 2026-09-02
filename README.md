# LinuxVoiceInput

Linux 下的**本地**语音输入法（Rust + Python）。切换输入源或按热键即可说话，
文字以输入法 preedit 的形式实时跟随光标，回车后经润色整段上屏——
识别在本地完成，语音与文本不出机器。

当前形态：`lvi daemon`（常驻识别服务）+ `lvi-ibus-engine`（IBus 引擎薄壳），
已在本机 GNOME/X11 + PipeWire 环境日常使用。

## 功能

- **流式草稿**：静音不误触发；语音按 25s 分段定稿 + 尾部滚动重识别，
  识别结果经 IBus preedit 内联跟随光标，长会话不卡不漂
- **回车润色**：整段音频重新识别并润色——热词注入、中文口头标点
  （「句号」「换行」→ 「。」「换行符」）、繁→简统一、防幻觉护栏（终稿异常
  缩短自动回退草稿）、长音频按 ≤18s 分块顺序润色
- **热词与自定义规则**：`~/.config/linux-voice-input/hotwords.txt` 每行一个
  热词；`post-rules.toml` 自定义替换规则，优先级高于内置口头标点
- **药丸状态窗**：override-redirect 顶层组件（永不夺焦点），位于光标所在
  显示器底部居中；点击主体=开始/提交，点 ✕=取消
- **麦克风热插拔容错**：采集线程意外退出时自动结束会话，不再僵死

## 环境要求

- Linux + X11 会话（GNOME 桌面验证；Wayland 见路线图）
- PipeWire 或 PulseAudio（经 libpulse 客户端 API 采集）
- IBus（GNOME 自带）
- Rust stable（构建）；`libpulse-dev` 与 `pkg-config`

## 模型准备

识别基于 [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) 离线模型，
放在 `~/models/linux-voice-input/`：

```
~/models/linux-voice-input/
├── qwen3-asr-0.6b/                # 终稿引擎（热词支持）
├── sensevoice-small/2024-07-17/   # 草稿引擎（最快）与降级兜底
└── silero-vad/silero_vad.onnx     # 语音分段（live/dictate 模式）
```

模型文件请从对应发布方获取（SenseVoice / Qwen3-ASR / Silero-VAD），
各自许可见 [NOTICE](NOTICE)。任一模型缺失时自动走降级链，两个 ASR 模型
都缺失则无法启动并给出提示。

## 构建与安装

```bash
# 1. 构建（需要 libpulse-dev、pkg-config）
cargo build --release --features mic

# 2. 安装 IBus 引擎（用户级，免 root）
./scripts/install-ibus-engine.sh
ibus restart

# 3. 启动常驻服务
./target/release/lvi daemon            # 日志建议重定向，内含听写明文
```

在 GNOME「设置 → 键盘 → 输入源」中添加「语音输入 (lvi)」，用
`Super+Space` 切换输入源即可开始语音输入。

## 使用

| 操作 | 效果 |
|---|---|
| 切到 lvi 输入源（或 `Ctrl+Alt+Space`） | 开始录音，说话即见流式草稿 |
| 回车 | 停止采集，整段润色后替换上屏 |
| Esc | 取消并清掉草稿 |
| 切走输入源 | 等效回车（提交） |
| 点击药丸 / 药丸 ✕ | 开始/提交 / 取消 |

`lvi mic-test`：3 秒采集诊断（分块数、样本数、峰值），排查麦克风问题。

### 控制接口（UDS/JSON）

`$XDG_RUNTIME_DIR/lvi-input.sock`（权限 0600）。按行发送命令：
`start` / `stop` / `finalize` / `cancel`；daemon 按行推送 JSON 事件：
`state` / `partial` / `final` / `cancelled`（`{"type":"final","text":"…"}`）。

## 架构

```
┌──────────────┐  UDS/JSON  ┌──────────────────────────────┐
│ IBus 引擎     │◄─────────►│ lvi daemon（协调线程，单点状态）│
│ (Python 薄壳) │  preedit/  │  ┌──────────┐  ┌──────────┐  │
└──────────────┘  commit    │  │草稿引擎线程│  │终稿引擎线程│  │
       ▲                     │  └──────────┘  └──────────┘  │
       │ IBus 协议            │  mic 线程 ─ 热键 ─ 药丸渲染    │
       ▼                     └──────────────────────────────┘
  任意应用的光标                        │ lvi-core 端口（ADR-011）
                                       ▼
                     sherpa-onnx（SenseVoice / Qwen3-ASR）
```

- **lvi-core**：纯领域逻辑——状态机、AsrProvider/AudioInput 端口、后处理规则，
  不含 I/O，`cargo test --workspace` 即测
- **lvi-platform-x11**：平台适配——libpulse 麦克风、X11 全局热键、
  override-redirect 药丸、文本注入
- **lvi-engine-sherpa**：sherpa-onnx 引擎插件（草稿/终稿/VAD 分段）
- **engines/ibus**：IBus 引擎薄壳，只做事件翻译（daemon 事件 ↔ preedit/commit）

设计决策见 [docs/architecture.md](docs/architecture.md)，兼容路线
（IBus → fcitx5 → Wayland）见 [docs/roadmap.md](docs/roadmap.md)。

## 开发与测试

```bash
cargo test --workspace                 # 单元测试（重采样契约/状态机/后处理）
./scripts/night/e2e-once.sh            # 单轮端到端回归（monitor 源回放音频）
./scripts/night/sweep.sh               # 参数扫描回归
./target/release/lvi dictate xx.wav    # 离线听写演示（无 GUI 全流程）
```

## 故障排查：录到的是系统声音而不是人声

`pactl get-default-source` 若指向 `*.monitor`（系统输出回环），daemon 听到
的就是外放/系统音而非人声，表现为 preedit 出现莫名的词或不出字。daemon
每次开麦会打印 `[mic] 采集源: …`；用 `start.sh` 启动会自动解析 USB 麦名字
并以 `LVI_PULSE_SOURCE` 锁定，不受系统默认切换影响。

## 已知限制

- 仅支持 X11 会话；Wayland 需不同的注入/全局热键机制（见路线图）
- 流式草稿按 25s 分段定稿：段边界可能切在词中间，个别边界词识别略差
- 48k→16k 为线性插值重采样，无抗混叠滤波（对语音识别影响很小）
- daemon 日志与 IBus 引擎日志含听写明文（文件权限已收紧为属主可读），
  敏感场景请注意日志去向
- `lvi live` 为 overlay 过渡形态（无 GUI，注入经剪贴板粘贴），主推 daemon

## License

Apache-2.0，见 [LICENSE](LICENSE) 与 [NOTICE](NOTICE)。
