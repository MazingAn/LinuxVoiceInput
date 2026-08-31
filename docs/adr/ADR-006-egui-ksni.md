# ADR-006 UI 路线：egui + ksni（无 GTK）

状态：已接受（2026-08-31）

## 背景

UI 需求：录音悬浮状态窗、设置面板、历史/纠错列表、系统托盘。约束：X11+GNOME；架构上 GUI 只是状态快照的观察者（ADR-004）；单二进制分发（ADR-001）。已知风险：Tauri 系 tray-icon 在 Linux 走 GTK 路径，与 eframe/winit 主循环存在集成冲突，且引入整棵 GTK 依赖树。

## 决策

1. **eframe/egui**：悬浮窗与设置界面。即时模式 GUI，无 CSS/DSL，状态快照渲染模型与 ADR-004 天然契合。
2. **ksni**：系统托盘。纯 Rust、基于 zbus 的 DBus StatusNotifierItem 实现，无 GTK/C 依赖，独立线程运行，与 winit 主循环无冲突（已验证维护状态与协议测试）。
3. 已知并接受：GNOME 原生不支持 SNI，用户需装 AppIndicator 扩展——任何托盘方案在 GNOME 下都绕不开，写入 README 依赖说明与首次运行提示。

## 被否决的备选项

- **GTK 应用**：GNOME 原生感最好，但绑定 GTK 生态、Rust 契合度一般、开发效率低，且把 GUI 主循环让给 GTK 与 ADR-004 的 headless 测试目标冲突。
- **tray-icon + egui 混用**：可行但需 GTK main loop 共存与事件转发胶水，依赖树重、坑多。
- **Tauri/web 前端**：界面可以更"现代"，但引入 Node 工具链与双运行时，违背单二进制与轻量常驻的目标。

## 后果

- 正面：进程内无 GTK；GUI 层极薄，可整体替换而不动 core。
- 负面：egui 的"应用感"弱于原生控件（无系统主题集成）；ksni 依赖 DBus session 存在（桌面会话内恒真）。

## 验证方式

- 构建产物 `ldd` 无 `libgtk`；
- headless 测试证明移除 GUI 后 core 全功能可用；
- X11+GNOME（带 AppIndicator 扩展）手动冒烟：悬浮窗、托盘菜单、热键三入口并行工作。
