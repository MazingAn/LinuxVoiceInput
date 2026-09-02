# LinuxVoiceInput

Linux 下的**本地**语音输入法（Rust + Python）。切换输入源或按热键即可说话，
文字以输入法 preedit 的形式实时跟随光标，回车后经润色整段上屏——
识别在本地完成，语音与文本不出机器。

当前形态：`lvi serve`（常驻识别服务）+ `lvi-ibus-engine`（IBus 引擎薄壳），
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

识别基于 [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) 的离线 ONNX 模型。
默认放在 `~/models/linux-voice-input/`（可用环境变量 `LVI_MODELS_DIR`
把整个目录重定位到别处）。

| 模型 | 角色 | 目录 | 必需文件 | 缺失时 |
|---|---|---|---|---|
| SenseVoice Small | 草稿引擎（首选） | `sensevoice-small/2024-07-17/` | `model.int8.onnx`、`tokens.txt` | 草稿自动降级为 Qwen3 |
| Qwen3-ASR 0.6B | 终稿引擎（首选，支持热词） | `qwen3-asr-0.6b/` | `conv_frontend.onnx`、`encoder.int8.onnx`、`decoder.int8.onnx`、`tokenizer/` | 终稿自动降级为 SenseVoice |
| Silero VAD | 语音分段 | `silero-vad/silero_vad.onnx` | 同名单文件 | 仅 `live`/`dictate` 受影响，**daemon 不需要** |

即：**只跑 daemon 至少需要一个 ASR 模型**；两个都装则草稿/终稿各司其职，
两个都缺则启动失败并提示。

### 下载

- **SenseVoice Small**：[sherpa-onnx Releases](https://github.com/k2-fsa/sherpa-onnx/releases)
  → `asr-models` 标签 → `sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17`，
  取其中的 `model.int8.onnx` 与 `tokens.txt`
- **Silero VAD**：同仓库 → `vad-models` 标签 → `silero_vad.onnx`
- **Qwen3-ASR 0.6B**：sherpa-onnx Releases，或 ModelScope 的导出版
  （本机验证过：[zengshuishui/Qwen3-ASR-onnx](https://modelscope.cn/models/zengshuishui/Qwen3-ASR-onnx)）

### 换成自己的模型

任何 sherpa-onnx 兼容的 SenseVoice / Qwen3-ASR 导出模型都可以用：按上表
的目录与文件名放进去即完成替换（注意 SenseVoice 的版本子目录名
`2024-07-17` 是路径的一部分）。识别语言可用环境变量 `LVI_LANG` 调整
（默认 `zh`，仅作用于 SenseVoice，支持 `en`/`ja`/`ko`/`yue`）。

## 构建与安装

```bash
# 1. 构建（需要 libpulse-dev、pkg-config）
cargo build --release --features mic

# 2. 安装 IBus 引擎（用户级，免 root）
./scripts/install.sh
ibus restart

# 3. 安装并启动（构建 + IBus 引擎 + systemd 用户服务）
./scripts/install.sh
# 或手动前台运行：./target/release/lvi serve
```

在 GNOME「设置 → 键盘 → 输入源」中添加「语音输入 (lvi)」，用
`Super+Space` 切换输入源即可开始语音输入。

## 使用

| 操作 | 效果 |
|---|---|
| 切到 lvi 输入源 | 开始录音，说话即见流式草稿 |
| 全局热键（默认 `Ctrl+Alt+Space`） | 开始/提交——**仅在语音输入源激活时生效**，不与其它输入法冲突 |
| 回车 | 停止采集，整段润色后替换上屏 |
| Esc | 取消并清掉草稿 |
| 切走输入源 | 等效回车（提交） |
| 点击药丸 / 药丸 ✕ | 开始/提交 / 取消 |

`lvi mic-test`：3 秒采集诊断（分块数、样本数、峰值），排查麦克风问题。

### 自定义热键

默认 `Ctrl+Alt+Space`。两种方式（CLI 优先于配置文件）：

```bash
# 临时：本次运行生效
lvi serve --hotkey "super+space"
```

或写入 `~/.config/linux-voice-input/config.toml` 后重启服务：

```toml
hotkey = "super+space"
```

```bash
systemctl --user restart lvi
```

写法：修饰键在前（`ctrl` / `shift` / `alt` / `super`），末位为主键
（字母、数字、`space`、`f2`、`,` 等，大小写不限）。

热键仅在 **lvi 输入源激活时**生效（防止与其它输入法的快捷键冲突、
防止文字落不进输入框的无效采集）；图形化的热键设置暂未提供，
修改 config.toml 后 `systemctl --user restart lvi` 即可。

### 控制接口（UDS/JSON）

`$XDG_RUNTIME_DIR/lvi-input.sock`（权限 0600）。按行发送命令：
`start` / `stop` / `finalize` / `cancel`；daemon 按行推送 JSON 事件：
`state` / `partial` / `final` / `cancelled`（`{"type":"final","text":"…"}`）。

## 架构

```
┌──────────────┐  UDS/JSON  ┌──────────────────────────────┐
│ IBus 引擎     │◄─────────►│ lvi serve（协调线程，单点状态）│
│ (Python 薄壳) │  preedit/  │  ┌──────────┐  ┌──────────┐  │
└──────────────┘  commit    │  │草稿引擎线程│  │终稿引擎线程│  │
       ▲                     │  └──────────┘  └──────────┘  │
       │ IBus 协议            │  mic 线程 ─ 热键 ─ 药丸渲染    │
       ▼                     └──────────────────────────────┘
  任意应用的光标                        │ lvi-core 端口
                                       ▼
                     sherpa-onnx（SenseVoice / Qwen3-ASR）
```

## 仓库结构

```
├── crates/
│   ├── lvi-core/            领域核心：会话状态机、AsrProvider/AudioInput 端口、
│   │                        后处理规则（无 I/O，平台差异不进核心）
│   ├── lvi/                 应用壳：serve（常驻服务，主形态）/ live（过渡）/ mic-test / dictate
│   ├── lvi-platform-x11/    X11 平台适配：libpulse 麦克风、全局热键、药丸窗、文本注入
│   ├── lvi-engine-sherpa/   识别引擎：SenseVoice（草稿）/ Qwen3-ASR（终稿）/ silero VAD
│   └── lvi-spike/           引擎与热词通道验证 CLI
├── engines/ibus/            IBus 输入法引擎（Python 薄壳：daemon 事件 ↔ preedit/commit）
├── docs/                    architecture.md 现行架构 · roadmap.md 兼容路线 · research/ 竞品调研
├── scripts/
│   ├── install.sh           安装器：构建 + 二进制 + IBus 引擎 + systemd 用户服务
│   └── night/               夜间回归：e2e-once.sh（单轮 E2E）/ sweep.sh（参数扫描）
└── start.sh                 开发快捷启动（正式安装用 scripts/install.sh）
```

- **接口隔离**：核心只面向端口编程；发行版/桌面/引擎差异全部挡在适配层，
  换声音服务、显示服务或输入法框架都不触碰核心。
- 详细设计（控制接口协议、识别流水线、适配器契约）见
  [docs/architecture.md](docs/architecture.md)；兼容路线（IBus → fcitx5 →
  Wayland）见 [docs/roadmap.md](docs/roadmap.md)。
## 开发与测试

```bash
cargo test --workspace                 # 单元测试（重采样契约/状态机/后处理）
./scripts/night/e2e-once.sh            # 单轮端到端回归（monitor 源回放音频）
./scripts/night/sweep.sh               # 参数扫描回归
./target/release/lvi dictate xx.wav    # 离线听写演示（无 GUI 全流程）
```

## 故障排查：录到的是系统声音而不是人声

若默认输入源被切到 `*.monitor`（系统输出回环），录到的就是外放/系统音。
daemon 开麦时会自动避开回环源、改用第一支真实输入源，并打印实际采集源
（`[mic] 采集源: …`）；如需固定某支麦克风，设置 `LVI_PULSE_SOURCE=<源名>`
（`pactl list short sources` 可查询源名）。

## 已知限制

- 仅支持 X11 会话；Wayland 需不同的注入/全局热键机制（见路线图）
- 流式草稿按 25s 分段定稿：段边界可能切在词中间，个别边界词识别略差
- 48k→16k 为线性插值重采样，无抗混叠滤波（对语音识别影响很小）
- daemon 日志与 IBus 引擎日志含听写明文（文件权限已收紧为属主可读），
  敏感场景请注意日志去向
- `lvi live` 为 overlay 过渡形态（无 GUI，注入经剪贴板粘贴），主推 daemon

## License

Apache-2.0，见 [LICENSE](LICENSE) 与 [NOTICE](NOTICE)。
