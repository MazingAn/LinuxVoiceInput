//! 状态机与事件语义（ADR-004 / ADR-005 / ADR-012）。
//!
//! - 唯一状态拥有者：协调线程，事件经通道汇入（ADR-004；上下文信号走独立
//!   broadcast 通道，ADR-011 增补）
//! - 流式主路径：Recording(StreamingDraft) → Committed(Optimizing) → Replaced；
//!   ESC 取消；VAD 仅分段不结束（ADR-012）
//! - PTT / Toggle 双迁移表与接续队列（深度 1）（ADR-005）
