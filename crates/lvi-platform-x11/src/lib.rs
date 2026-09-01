//! # lvi-platform-x11 —— Linux 桌面适配器（ADR-011）
//!
//! 只做机制，不含策略。当前实现：
//! - [`injector::TextInjectorX11`]：文本注入（enigo x11rb 纯 Rust XTest 路径，
//!   无 GTK / libxdo）。草稿增量模拟按键；替换退格清稿 + 最终文本；
//!   diff 为零跳过（ADR-012 主模式 A + 增强 C）。
//! - `mic`（feature 门控）：[`mic::MicInput`] —— cpal 库路线采集（ADR-003/011）：
//!   RT 回调只写无锁 SPSC 环形缓冲，消费线程做混音/重采样并交付 16kHz mono 分块。
//!   编译要求 libasound2-dev + pkg-config。
//! - cursor：全局光标位置查询（悬浮窗跟随光标）
//! - ContextSource / HotkeySource / TrayFront 随一期增量落位。

pub mod cursor;
pub mod pill;
pub mod wm;
pub mod injector;

#[cfg(feature = "mic")]
pub mod mic;
