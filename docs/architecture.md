# 架构

> 语音输入法 lvi 的现行架构。本文档只描述**当前设计**，不记录变更历史。
> 配套：[roadmap.md](roadmap.md)（兼容分支与实施顺序）、
> [research/competitor-interaction.md](research/competitor-interaction.md)（交互模式参考）。

## 1. 定位与形态

lvi 是一个**语音输入法**：用户以语音替代键盘，文字通过操作系统的**输入法框架**
进入任意应用的任意光标位置。形态由三部分组成：

```
┌─────────────────┐   DBus（控制接口）   ┌──────────────────┐
│   lvi-daemon    │◄──────────────────►│   IM 适配器       │◄─► 应用光标
│ 能力中枢（Rust） │  会话/事件/配置      │ ibus / fcitx5 /  │
│ 采集·识别·热区   │                    │ wayland（薄壳）   │
└─────────────────┘                    └──────────────────┘
```

- **lvi-daemon**：常驻能力中枢，与输入法框架无关。负责音频采集、识别、
  上下文、后处理、会话管理，对外暴露唯一的控制接口。
- **IM 适配器**：每个输入法框架一个薄壳，只做三件事——**激活、preedit 呈现、
  commit 提交**。框架保证文本落在光标处、焦点由框架跟踪，不做任何
  模拟按键 / 剪贴板 / 焦点操作。

**设计铁律**：daemon 内不允许出现任何输入法框架相关代码；适配器内不允许
出现识别与状态逻辑。两侧仅通过控制接口对话。

## 2. lvi-daemon

### 2.1 模块

| 模块 | 职责 | 关键特性 |
|---|---|---|
| audio | 麦克风采集 | libpulse 路线（PipeWire 兼容 API，parec 同款实证可靠）；阻塞读模型天然无 RT 回调问题；采集增益可配（LVI_MIC_GAIN） |
| vad | 语音分段 | silero；强制切段上限（连续说话必出草稿） |
| asr | 识别引擎集合 | 双引擎分工：草稿=最快引擎（SenseVoice），终稿=质量引擎（Qwen3+热词）；三级开放（进程内/UDS/HTTP） |
| hotzone | 上下文热区 | L0 注入窗口 / L1 缓存 / L2 冷库；时间衰减×频次+主题相关度 |
| post | 文本后处理 | 口头标点规则（句号/逗号/换行…）、防幻觉护栏、防回显剥离 |
| session | 会话状态机 | 纯函数状态机：Idle→Recording→Optimizing→Idle |
| asset | 模型资产 | 清单驱动、校验和、预热、多版本 |

### 2.2 识别性能基线（实测）

| 阶段 | 引擎 | 延迟 | 说明 |
|---|---|---|---|
| 草稿 | SenseVoice int8 (CPU) | RTF 0.018，段后 ~40ms | 说出即见 |
| 终稿 | Qwen3-ASR 0.6B int8 (CPU) | RTF 0.15~0.20，5s 话音 ~0.8s | 含热词与后处理 |

### 2.3 控制接口（DBus）

服务名 `org.lvi.Input`，路径 `/org/lvi/Input`：

| 成员 | 类型 | 语义 |
|---|---|---|
| StartSession | 方法 | 开始一轮听写（返回 session id） |
| StopSession | 方法 | 结束录音，进入终稿优化 |
| CancelSession | 方法 | 取消并清除 preedit |
| Partial | 信号 | 流式草稿片段（驱动 preedit） |
| Final | 信号 | 终稿文本（驱动 commit） |
| StateChanged | 信号 | 空闲/录音/优化（驱动指示 UI，如有） |

### 2.4 会话语义（输入法语义）

```
空闲 ──激活──► 录音 ──结束──► 优化 ──► commit（框架落点）
  ▲                                  │
  └────────────── 完成 ◄─────────────┘
录音中：Partial 信号持续驱动 preedit（应用内光标处内联显示）
任何阶段：Cancel → preedit 清除 → 空闲
```

不使用回车提交、不模拟退格、不触碰剪贴板。

## 3. IM 适配器契约

每个适配器实现同一张映射表：

| 框架事件 | daemon 调用 | 框架 API（以 ibus 为例） |
|---|---|---|
| 引擎被激活（输入源切换/热键） | StartSession | enable/disable 由框架管理 |
| daemon Partial 信号 | — | `update_preedit_text`（内联流式） |
| daemon Final 信号 | — | `commit_text`（光标处上屏） |
| 用户取消（Esc 等） | CancelSession | `clear_preedit_text` |
| 引擎失焦/切走 | StopSession 或 Cancel | 由框架的 focus 事件驱动 |

适配器是**无业务逻辑的翻译层**：Python（ibus，GI 绑定）、C++（fcitx5 addon）、
C（wayland zwp_input_method_v2）。

## 4. 兼容矩阵与分支策略

| 分支 | 框架 | 覆盖 | 状态 |
|---|---|---|---|
| B1 | IBus | GNOME 默认会话（本机现行） | **路线主线，先行** |
| B2 | fcitx5 addon | KDE/中文用户常见配置 | B1 验证后 |
| B3 | Wayland IM（zwp_input_method_v2） | Wayland 会话 | B1 验证后 |
| fallback | overlay 注入（XTest+剪贴板） | 无 IM 框架环境调试 | 保留代码，非产品路径 |

分支逐个实现，共享同一 daemon 与控制接口；适配器新增不触碰 daemon。

## 5. 设计原则

1. **库优先**：能力在 `lvi-core`（平台无关、可 headless 测试），壳与适配器是薄层。
2. **三级 Provider 开放**：进程内插件 / 本机 sidecar / OpenAI 兼容端点，等价接入。
3. **双引擎分工**：草稿求快，终稿求准；降级链 + 冒烟预检 + deadline。
4. **热区分层**：全局/App/题区配额混合注入；自然语言段落优先（引擎支持时），词表兜底。
5. **防幻觉三原则**：模板化措辞、长度上限、终稿异常缩短即回退草稿。
6. **忠实性**：后处理只替换明确口头指令词（句号/逗号/换行…），不做激进改写。
7. **全本地**：识别/上下文/资产零外联；L2 云端端点为可选显式配置。
8. **实测驱动**：每个机制必须有自动化 E2E 与指标（CER/延迟/回归）背书。

## 6. 隐私与部署

- 识别、知识库、历史记录全部本地；唯一网络行为是用户显式配置的 L2 端点。
- 模型资产：`~/models/linux-voice-input/<id>/<version>/`，清单+校验和。
- 用户配置：`~/.config/linux-voice-input/`（hotwords.txt、post-rules.toml、config.toml）。
