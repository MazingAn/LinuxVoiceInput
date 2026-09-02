//! # lvi-core —— 领域核心
//!
//! 定位：全部业务逻辑的唯一归宿；GUI/CLI/平台层只是薄壳，禁止反向依赖本 crate。
//!
//! 功能：[`session`] 会话状态机、[`asr`] 识别引擎端口、[`audio`] 采集端口
//! 与重采样、[`post`] 文本后处理。
//!
//! 设计原则：无 I/O、无平台依赖；只面向端口编程，发行版/桌面/引擎差异
//! 全部挡在外层适配 crate——换声音服务、显示服务、识别引擎都不触碰核心。

pub mod asr;
pub mod audio;
pub mod post;
pub mod session;
