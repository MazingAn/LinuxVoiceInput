//! # lvi-core —— 领域核心
//!
//! 库优先拓扑：全部领域逻辑位于本 crate，GUI/CLI/平台层只是薄壳。
//! 本 crate 禁止依赖 GUI 与平台 crate（依赖方向由 workspace 拓扑保证）。
//!
//! 接口隔离：核心只面向下列端口编程，发行版/桌面/引擎差异全部挡在
//! 外层适配 crate——换声音服务、换显示服务、换识别引擎都不触碰核心：
//! - [`asr`]：AsrProvider 端口（进程内插件 / sidecar / HTTP 端点皆可实现）
//! - [`audio`]：AudioInput 端口（libpulse / ALSA 直连皆可实现）
//! - [`session`]：听写会话状态机（纯逻辑，无 I/O）
//! - [`post`]：文本后处理（口头标点 / 幻觉过滤 / 繁简统一）

pub mod asr;
pub mod audio;
pub mod post;
pub mod session;
