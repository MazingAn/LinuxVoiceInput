# 兼容路线图

> 原则：daemon 一次做对，IM 适配器按框架分支逐个落地。
> 每个里程碑有明确的验证门，通过才进入下一个。

## M0 架构落地（已完成）

- [x] daemon 化：`lvi live` 协调核心演进为常驻服务；控制接口 v1 采用
      UDS/JSON 按行协议（`start/stop/finalize/cancel` + `state/partial/
      final/cancelled` 事件），DBus 留待出现跨桌面总线需求时再评估
- [x] 会话语义改造：Partial→preedit、Final→commit 的映射就位
- [ ] 夜间 E2E 迁移到 daemon 级（当前 scripts/night 驱动 live 形态，
      与 daemon 共享核心 crate；迁移非阻塞）

## M1 IBus 分支（B1 主线，已完成）

覆盖：GNOME 默认会话（X11；ibus-daemon 常驻）。

- [x] **PoC 验证门**：最小 Python IBus 引擎，`commit_text` 落光标处
- [x] 引擎骨架：激活/停用生命周期对接 daemon 会话；多实例退役防重复消费
- [x] preedit 流式：Partial → `update_preedit_text`（内联草稿）
- [x] commit：Final → `commit_text`；取消 → 清除 preedit
- [x] 注册与打包：`~/.local/share/ibus/component/lvi.xml`（用户级，免 root）
- **验收**：在 gedit / 浏览器输入框 / 终端三个场景，语音输入文字落在光标处，
  已有内容追加正确，中途切换窗口行为符合输入法预期

## M2 能力补全（进行中）

- [x] 药丸状态窗（override-redirect，底部居中，可点击）
- [x] 终稿热词注入与口头标点后处理；流式草稿 25s 分段定稿
- [ ] 终稿上下文增强：段落级 context 注入（需支持 context 通道的引擎端点）
- [x] 可配置全局热键（`--hotkey` / config.toml，默认 Ctrl+Alt+Space）
- [x] 热键门控：仅在语音输入源激活时生效，避免与其它输入法冲突
- [ ] 图形化热键设置（GNOME 自定义快捷键集成或 kimpanel）
- [ ] 托盘/面板可选显示（录音/优化状态）
- [ ] 参数收敛：夜间扫描的调参结论固化为默认值

## M3 fcitx5 分支（B2）

覆盖：KDE 及中文社区常见配置。

- [ ] 技术选型：C++ addon（完整）vs fcitx5-lua（轻量）——以 M1 的接口经验评估
- [ ] addon 对接同一 UDS 控制接口，preedit/commit 映射同 M1
- **验收**：同 M1 三场景，fcitx5 激活方式下

## M4 Wayland 分支（B3）

覆盖：Wayland 会话（zwp_input_method_v2 协议）。

- [ ] 协议适配器（C/Rust）：虚拟键盘 + input method 上下文
- [ ] 平台层 Wayland 实现：全局热键与文本注入需走 compositor 协议
      （AudioInput 端口与显示服务无关，libpulse 实现可直接复用）
- **验收**：Hyprland/GNOME Wayland 会话同 M1 验收

## 横切约束（所有分支）

- daemon 控制接口是唯一对接面；适配器零业务逻辑
- 每个 milestone 的验收以自动化 E2E + 真实应用三场景为准
- 不新增过程性文档；架构变化直接更新 [architecture.md](architecture.md)
