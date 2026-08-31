# ADR-002 外部 Provider 协议：OpenAI 兼容 + system message 承载 context

状态：已接受（2026-08-31）

## 背景

ADR-001 要求 L2（网络端点）级别的开放。需要一种协议让第三方模型服务可接入。已知事实：Qwen3-ASR 的上下文注入走 chat template 的 system 槽位（源码级验证，`transcribe(audio, context=...)` 内部转为 system message）；vLLM 原生暴露 OpenAI 兼容端点，且社区已验证可通过 `/v1/chat/completions` 的 system message 注入提示（issue #186 即此用法）。

## 决策

**不自造协议。** L2 协议约定为：

1. 端点：OpenAI 兼容 `/v1/chat/completions`（音频以 `input_audio` 内容块传递）或 `/v1/audio/transcriptions`；
2. **context 约定**：以 system message 承载，措辞遵循模板化句式（见 ADR-008）；
3. 能力发现：不假设端点支持 context，由配置声明 + 一次探测性健康检查确认。

L1（UDS sidecar）协议**暂缓定义**：等出现真实的 sidecar 需求再定，避免设计无人使用的协议。

## 被否决的备选项

- **自研 RPC 协议（gRPC/自定义 MessagePack）**：表达力更强（N-best、时间戳、deadline 都可一等公民），但零生态——每一个接入者都要先实现我们的协议，与开放性目标背道而驰。
- **仅支持进程内 trait**：最简单，但把"用别人的模型"限制在"会用 Rust 编译插件"的人群。

## 后果

- 正面：vLLM/任何 OpenAI 兼容 ASR 服务零成本接入；云端切换只是改配置。
- 负面：OpenAI transcription schema 无法携带 context（无 system 字段），需统一走 chat completions 或接受降级；N-best 等扩展字段在 L2 上可能拿不到——契约中 N-best 为可选，热词重排策略必须能在"只有 top-1"时工作。

## 验证方式

- 集成测试：对本机 vLLM 起的 Qwen3-ASR，用纯 HTTP 客户端完成带 context 的识别；
- 契约测试：探测逻辑能正确识别"端点不支持 context"并降级到两阶段策略。

## 增补（2026-08-31，第 0.5 步 spike：嵌入式 context 通道的实测边界）

源码级确认（sherpa-onnx 1.13.6 Rust 绑定 `OfflineQwen3ASRModelConfig`）：嵌入式 Qwen3-ASR 有 **`hotwords: Option<String>` 词表偏置通道**（已实测生效），但**无自然语言 context/system 通道**。因此 L0 注入窗口按引擎能力双模式输出：

- **词表模式**（嵌入式引擎）：L0 的词条以热词列表传入 `hotwords`；
- **自然语言段落模式**（L2 端点，Qwen3-ASR 官方 context 能力完整发挥）：经 system message 注入。

ADR-008 的"自然语言段落优于词表"结论仅在 L2 模式下完全兑现；嵌入式主路径在词表模式运行，两者共用同一 L0 词条集合。
