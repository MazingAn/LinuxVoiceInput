//! # lvi-core —— 领域核心（ADR-001）
//!
//! 库优先拓扑：全部领域逻辑位于本 crate，GUI/CLI/平台层只是薄壳。
//! 铁律：本 crate 禁止依赖 GUI 与平台 crate（依赖方向由 workspace 拓扑保证）。
//!
//! 模块与 ADR 的对应关系：
//! - [`asr`]：AsrProvider 端口、路由与降级链（ADR-001 / ADR-002 / ADR-009 / ADR-012）
//! - [`session`]：状态机与事件语义（ADR-004 / ADR-005 / ADR-012）
//! - [`audio`]：AudioInput 端口与音频基础设施（ADR-003 / ADR-011）
//! - [`post`]：文本后处理（口头标点 / 幻觉过滤 / 繁简统一）

pub mod asr;
pub mod audio;
pub mod post;
pub mod session;
