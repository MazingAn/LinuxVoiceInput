//! AsrProvider 端口、路由与降级链。
//!
//! - 三级等价开放：L0 进程内插件 / L1 sidecar（预留）/ L2 OpenAI 兼容端点（ADR-001/002）
//! - 能力协商：context / streaming / N-best 由 `descriptor()` 声明（ADR-002 / ADR-012）
//! - 降级链与 deadline 传播、录音前冒烟预检（ADR-009）
