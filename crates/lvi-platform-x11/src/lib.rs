//! # lvi-platform-x11 —— X11 适配器（ADR-011）
//!
//! 只做机制，不含策略：监听系统事件并转译为 core 的语义事件，透传原始标题。
//! 覆盖五个端口的 X11 实现：
//! - ContextSource：x11rb + PropertyNotify（_NET_ACTIVE_WINDOW / WM_CLASS / 标题，节流 200ms）
//! - HotkeySource：global-hotkey（XGrabKey；听写期间动态注册 Enter/ESC，ADR-012）
//! - TextInjector：enigo（XTest / 剪贴板 + Ctrl+V，回显剥离后输出）
//! - AudioInput：cpal / ALSA（pipewire-alsa 桥）
//! - TrayFront：ksni / DBus（无 GTK）
