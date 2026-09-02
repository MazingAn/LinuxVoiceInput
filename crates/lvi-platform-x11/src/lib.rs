//! # lvi-platform-x11 —— Linux 桌面适配层
//!
//! 定位：发行版/桌面环境差异的隔离边界（当前为 X11 会话）。
//!
//! 功能：[`injector::TextInjectorX11`] 文本注入、[`mic::MicInput`] 麦克风
//! 采集（feature `mic`）、[`pill::PillOverlay`] 状态药丸。
//!
//! 设计原则：只做机制不含策略——核心与 daemon 面向 lvi-core 端口编程，
//! 换显示服务 = 换本层实现，核心零改动。Wayland 预留为平级实现：
//! 注入走输入法协议/virtual-keyboard，全局热键走 compositor 协议。

pub mod injector;
pub mod pill;

#[cfg(feature = "mic")]
pub mod mic;
