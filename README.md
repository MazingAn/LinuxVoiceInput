# LinuxVoiceInput

Linux 下的语音输入法（Rust + Python）。按住热键说话，文字通过输入法框架
直接落在任意应用的任意光标位置——本地识别、上下文感知、零外联。

> 当前状态：**核心能力已完成并经夜间自动化验证，正在输入法化**
> （overlay 原型退役，转向 IBus 引擎，见 [docs/roadmap.md](docs/roadmap.md)）。

## 使用（当前过渡形态）

```bash
cargo build --release --features mic
./target/release/lvi live          # overlay 过渡模式：热键→草稿→提交
./target/release/lvi mic-test      # 麦克风诊断
```

- `Ctrl+Alt+Space`：开始/提交；说话时草稿实时上屏，提交后终稿替换
- 引擎：草稿 SenseVoice（最快）+ 终稿 Qwen3-ASR（最准），模型在
  `~/models/linux-voice-input/`

## 文档

| 文档 | 内容 |
|---|---|
| [docs/architecture.md](docs/architecture.md) | 架构（现行设计） |
| [docs/roadmap.md](docs/roadmap.md) | 兼容路线图（IBus → fcitx5 → Wayland） |
| [docs/research/competitor-interaction.md](docs/research/competitor-interaction.md) | 竞品交互模式参考 |

## 环境

X11 + GNOME、PipeWire、Rust stable；`libasound2-dev pkg-config`（构建）；
可选 NVIDIA GPU（CPU 已满足延迟预算）。托盘需 AppIndicator 扩展。
