# 兼容路线图

> 原则：daemon 一次做对，IM 适配器按框架分支逐个落地。
> 每个里程碑有明确的验证门，通过才进入下一个。

## M0 架构落地（当前）

- [ ] daemon 化：`lvi live` 协调核心演进为常驻服务，DBus 控制接口 v1
      （StartSession/StopSession/CancelSession + Partial/Final/StateChanged）
- [ ] 会话语义改造：Partial→preedit、Final→commit 的映射就位
- [ ] 夜间 E2E 迁移到 daemon 级（跨进程驱动会话，不再依赖 overlay）

## M1 IBus 分支（B1 主线）

覆盖：GNOME 默认会话（本机现行环境，ibus-daemon 已常驻）。

- [ ] **PoC 验证门**：最小 Python IBus 引擎，手动触发向当前输入上下文
      `commit_text`——GTK 应用与终端（XIM 桥）各验证一次光标位置与焦点安全
- [ ] 引擎骨架：激活/失焦生命周期对接 daemon 会话
- [ ] preedit 流式：Partial → `update_preedit_text`（内联草稿）
- [ ] commit：Final → `commit_text`；取消 → `clear_preedit_text`
- [ ] 注册与打包：`~/.local/share/ibus/component/lvi.xml`（用户级，免 root）
- **验收**：在 gedit / 浏览器输入框 / 终端三个场景，语音输入文字落在光标处，
  已有内容追加正确，中途切换窗口行为符合输入法预期

## M2 能力补全

- [ ] 热区系统接入会话流（终稿带热词与后处理已在 daemon 内，验证端到端效果）
- [ ] 激活方式完善：GNOME 输入源切换 + 可配置全局热键
- [ ] 状态指示：托盘/面板可选显示（录音/优化），复用现有 egui 壳或 kimpanel
- [ ] 参数收敛：夜间扫描的调参结论固化为默认值

## M3 fcitx5 分支（B2）

覆盖：KDE 及中文社区常见配置。

- [ ] 技术选型：C++ addon（完整）vs fcitx5-lua（轻量）——以 M1 的接口经验评估
- [ ] addon 对接同一 DBus 控制接口，preedit/commit 映射同 M1
- **验收**：同 M1 三场景，fcitx5 激活方式下

## M4 Wayland 分支（B3）

覆盖：Wayland 会话（zwp_input_method_v2 协议）。

- [ ] 协议适配器（C/Rust）：虚拟键盘 + input method 上下文
- [ ] 采集与注入在 Wayland 下的端口实现（AudioInput 已是 cpal；preedit 由协议承担）
- **验收**：Hyprland/GNOME Wayland 会话同 M1 验收

## 横切约束（所有分支）

- daemon 控制接口是唯一对接面；适配器零业务逻辑
- 每个 milestone 的验收以自动化 E2E + 真实应用三场景为准
- 不新增过程性文档；架构变化直接更新 [architecture.md](architecture.md)
