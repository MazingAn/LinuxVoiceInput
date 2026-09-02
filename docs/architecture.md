# 架构

> 语音输入法 lvi 的**现行**架构。本文档只描述当前设计与已验证的行为，
> 不含未实现的内容；计划中的分支见 [roadmap.md](roadmap.md)。

## 1. 定位与形态

lvi 是一个**语音输入法**：用户以语音替代键盘，文字经输入法框架落在
任意应用的任意光标处。识别全程本地，零外联。

```
┌──────────────┐  UDS/JSON 控制接口  ┌───────────────────┐
│ lvi serve    │◄──────────────────►│ IBus 引擎（Python）│──► 应用光标
│ 采集·识别·会话 │   命令上行/事件下行   │ preedit / commit   │
└──────────────┘                     └───────────────────┘
        ▲ sherpa-onnx（SenseVoice / Qwen3-ASR，进程内）
```

- **lvi serve**（`crates/lvi`）：常驻能力中枢。音频采集、双引擎识别、
  会话状态、文本后处理都在这里；对输入法框架只暴露一个 UDS 控制接口。
- **IBus 引擎**（`engines/ibus`）：无业务逻辑的翻译层，只做三件事——
  激活→开会话、partial 事件→`update_preedit_text`、final 事件→`commit_text`。
  换输入法框架（fcitx5 等）= 按同一协议另写薄壳，daemon 零改动。

## 2. 仓库与 crate 分层

| 位置 | 职责 |
|---|---|
| `crates/lvi-core` | 领域核心：会话状态机、AsrProvider/AudioInput 端口、后处理规则。无 I/O、无平台依赖，`cargo test` 直接覆盖 |
| `crates/lvi` | 应用壳：`serve`（主形态，常驻服务）/ `live`（过渡形态）/ `mic-test` / `dictate` |
| `crates/lvi-platform-x11` | 平台适配：libpulse 麦克风、X11 全局热键、药丸窗、文本注入 |
| `crates/lvi-engine-sherpa` | 识别引擎实现：SenseVoice（快）/ Qwen3-ASR（准，支持热词）/ silero VAD |
| `crates/lvi-spike` | 引擎与热词通道的验证 CLI |
| `engines/ibus` | IBus 引擎薄壳（Python） |
| `scripts/` | IBus 引擎安装、夜间回归（`night/`） |

**接口隔离**：核心只面向 `lvi-core` 中的端口编程；发行版/桌面/引擎差异
全部挡在适配 crate。换声音服务 = 换 `AudioInput` 实现，换显示服务 =
换平台 crate，换输入法框架 = 换引擎薄壳，核心零改动。

## 3. 控制接口（UDS/JSON）

`$XDG_RUNTIME_DIR/lvi-input.sock`，权限 0600。按行文本：

| 方向 | 内容 | 说明 |
|---|---|---|
| → daemon | `start` / `stop` / `finalize` / `cancel` | 精确匹配整行 |
| daemon → | `{"type":"state","text":"recording\|optimizing"}` | 状态迁移 |
| daemon → | `{"type":"partial","text":"…"}` | 流式草稿（驱动 preedit） |
| daemon → | `{"type":"final","text":"…"}` | 终稿（驱动 commit） |
| daemon → | `{"type":"cancelled","text":""}` | 会话取消 |

## 4. 会话与识别流水线

```
切换输入源/热键 ──► Recording ──回车──► Optimizing ──► commit 替换 preedit
        ▲                  │                │
        └──────────────────┴── Esc=取消 ───┘（丢弃音频与草稿）
```

- **采集**：libpulse 客户端 API（PipeWire/PulseAudio 通用）。开麦自动避开
  `.monitor` 回环源并打印实际采集源；48kHz 立体声 → 单声道 → 16kHz，
  每 1024 样本一块交付。
- **流式草稿**：静音不触发识别（自适应噪声基线防幻觉）；只对未定稿尾部
  （≤25s）滚动重识别，超出的最老分段顺次「定稿」（识别一次、文本只增）。
  草稿经单调门防闪烁，经 preedit 实时跟随光标。
- **终稿润色**：整段音频按 ≤18s 分块顺序识别后拼接，叠加热词注入、
  中文口头标点（「句号」→「。」）、繁→简、防幻觉护栏（终稿异常缩短自动
  回退草稿；纯标点草稿不算实义）。
- **会话代际**：终稿请求带代际 id，取消即作废在途与排队结果，迟到分块
  不会串进新会话。

### 识别性能基线（实测）

| 阶段 | 引擎 | 延迟 |
|---|---|---|
| 草稿 | SenseVoice int8（CPU） | RTF 0.018，段后 ~40ms |
| 终稿 | Qwen3-ASR 0.6B int8（CPU） | RTF 0.15~0.20 |

## 5. IBus 适配器契约

| 用户动作 | daemon 侧 | IBus API |
|---|---|---|
| 切到 lvi 输入源 | `engine-on` + `start`（开麦录音） | 激活由框架管理 |
| 切走 lvi 输入源 | `engine-off` | 停用由框架管理 |
| daemon partial 事件 | — | `update_preedit_text`（内联流式） |
| 回车（引擎拦截） | `finalize` | — |
| Esc（引擎拦截） | `cancel` | 清除 preedit |
| 切走输入源（录音中） | `stop`（等效提交） | 停用由框架管理 |
| daemon final 事件 | — | `commit_text`（光标处上屏） |

适配器是**无业务逻辑的翻译层**。多实例防护：同一进程内新 Engine 实例
创建时旧实例退役（断开连接、停止消费事件），同一条终稿不会被 commit
两次。daemon 不可达时不吞键，回车/Esc 原样放行；断线后每 10s 心跳重连，
按引擎状态恢复会话。

daemon 的全局热键只在 `engine-on`（语音输入源激活）时生效——非激活时
IBus 不会递交 preedit/commit，采集是无效的且易与其它输入法冲突。

## 6. 过渡形态与兼容分支

| 分支 | 框架 | 状态 |
|---|---|---|
| IBus 引擎（`engines/ibus`） | IBus（GNOME 默认） | **当前主线，日常使用中** |
| overlay 注入（`lvi live`） | 无输入法框架环境 | 保留为诊断/过渡路径；剪贴板粘贴 + XTest |
| fcitx5 / Wayland | fcitx5 addon、zwp_input_method_v2 | 见 [roadmap.md](roadmap.md)，对接同一控制接口 |

## 7. 设计原则

1. **库优先 + 端口隔离**：能力在 `lvi-core`（平台无关、可 headless 测试），
   壳与适配器是薄层；发行版差异不进核心。
2. **双引擎分工**：草稿求快（SenseVoice），终稿求准（Qwen3+热词）；
   模型缺失自动走降级链。
3. **防幻觉**：静音门 + 分段定稿 + 终稿异常缩短回退草稿，三道护栏。
4. **忠实性**：后处理只替换明确口头指令词（句号/逗号/换行…），单遍
   先到先得，用户规则优先。
5. **全本地**：识别、后处理零外联；听写明文只落本地日志（权限 0600）。
6. **实测驱动**：机制必须有自动化 E2E 与指标背书（`scripts/night/`）。

## 8. 隐私与部署

- 识别与文本全部本地处理；无任何网络行为。
- 模型资产：`~/models/linux-voice-input/`（可用 `LVI_MODELS_DIR` 重定向，文件清单见 README「模型准备」）。
- 用户配置：`~/.config/linux-voice-input/hotwords.txt`（热词）、
  `post-rules.toml`（自定义替换规则，优先级高于内置口头标点）。
- 日志含听写明文：`/tmp/lvi-daemon.log`、`/tmp/lvi-ibus-engine.log`
  （权限 0600），敏感场景注意日志去向。
