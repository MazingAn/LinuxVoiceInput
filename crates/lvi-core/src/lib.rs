//! # lvi-core —— 领域核心（ADR-001）
//!
//! 库优先拓扑：全部领域逻辑位于本 crate，GUI/CLI/平台层只是薄壳。
//! 铁律：本 crate 禁止依赖 GUI 与平台 crate（CI 以 `cargo tree` 校验依赖方向）。
//!
//! 模块与 ADR 的对应关系：
//! - [`context`]：信号端口与分区策略（ADR-010 / ADR-011）
//! - [`hotzone`]：热区三层与上下文注入（ADR-008 / ADR-010）
//! - [`asr`]：AsrProvider 端口、路由与降级链（ADR-001 / ADR-002 / ADR-009 / ADR-012）
//! - [`session`]：状态机与事件语义（ADR-004 / ADR-005 / ADR-012）
//! - [`asset`]：模型资产管理（ADR-007）

pub mod asr;
pub mod post;
pub mod audio;
pub mod asset;
pub mod context;
pub mod hotzone;
pub mod session;
