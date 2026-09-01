//! # lvi-platform-x11 —— Linux 桌面适配层
//!
//! 只做机制，不含策略。这一层是「发行版 / 桌面环境差异」的隔离边界：
//! 核心与 daemon 只依赖 lvi-core 的端口，换桌面环境 = 换本层的实现，
//! 核心代码零改动。
//!
//! 当前实现（X11 会话）：
//! - [`injector::TextInjectorX11`]：文本注入。x11rb 纯 Rust XTest，
//!   不依赖 enigo/xdotool（enigo 在部分会话 keymap 初始化会失败/阻塞）；
//!   内容走剪贴板粘贴，绕开输入法组合态
//! - [`mic::MicInput`]（feature `mic`）：libpulse 客户端 API 采集——
//!   PipeWire 与 PulseAudio 都兼容该 API，主流发行版开箱即用
//! - [`pill::PillOverlay`]：override-redirect 药丸状态窗（永不夺焦点）
//! - cursor / wm：全局光标查询、非激活窗口 hint
//!
//! Wayland 预留：端口不变，另写平级实现——注入改输入法协议 /
//! virtual-keyboard，全局热键改 compositor 协议，preedit 仍走 IBus。

pub mod cursor;
pub mod pill;
pub mod wm;
pub mod injector;

#[cfg(feature = "mic")]
pub mod mic;
