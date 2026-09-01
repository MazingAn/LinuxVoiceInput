# 架构决策记录（ADR）索引

每条 ADR 记录一个架构决策：背景、决策、被否决的备选项、后果与验证方式。
状态只有三种：`已接受` / `已否决` / `被 ADR-0XX 取代`。

| # | 标题 | 状态 |
|---|---|---|
| [001](ADR-001-library-first-topology.md) | 库优先拓扑与三级开放 Provider | 已接受 |
| [002](ADR-002-openai-compatible-provider-protocol.md) | 外部 Provider 协议：OpenAI 兼容 + system message 承载 context | 已接受 |
| [003](ADR-003-realtime-audio-thread.md) | 实时音频线程铁律与无锁 SPSC 缓冲 | 已接受 |
| [004](ADR-004-single-coordinator.md) | 单一协调线程拥有状态机，事件总线汇合 | 已接受 |
| [005](ADR-005-ptt-toggle-statemachine.md) | PTT/Toggle 双迁移表与接续语义 | 已接受 |
| [006](ADR-006-egui-ksni.md) | UI 路线：egui + ksni（无 GTK） | 已接受 |
| [007](ADR-007-asset-manager.md) | 模型资产管理层 | 已接受 |
| [008](ADR-008-hotzone-strategy.md) | 热区评分与上下文注入策略（含防回显） | 已接受 |
| [009](ADR-009-degradation-chain.md) | 降级链与 deadline 传播 | 已接受 |
| [010](ADR-010-partitioned-context-cache.md) | 上下文缓存的分层分区（全局/App域/题区） | 已接受 |
| [011](ADR-011-context-source-port.md) | 上下文信号源与平台端口抽象（端口与适配器） | 已接受 |
| [012](ADR-012-streaming-draft-commit.md) | 交互主路径：流式草稿 + 回车提交 + 整体优化 | 已接受 |
| [013](ADR-013-ibus-engine-presentation.md) | 呈现层转向：IBus 引擎取代 overlay 注入 | 已接受 |
