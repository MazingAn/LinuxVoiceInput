# ADR-013 呈现层转向：IBus 引擎取代 overlay 注入

状态：已接受（2026-09-01）

## 背景

一期以"overlay 悬浮窗 + XTest/剪贴板注入"交付识别结果。用户实测否定该交付机制（非功能本身）：已有内容时无法可靠追加、焦点切换后失效、文本错位到末尾、剪贴板被占用、为不夺焦点引入 WM_HINTS hack。根因：**输入法的标准形态是通过输入法框架的输入上下文交付文本**——光标处 commit、preedit 内联、框架跟踪焦点；overlay 注入在这三点上全部是模拟与猜测。

关键事实：用户会话中 **ibus-daemon 自 2026-08-08 持续运行**（GNOME 原生，`--xim` 桥接覆盖非 GTK 应用）；fcitx5 虽安装但未运行。

## 决策

1. **呈现层换成 IBus 引擎**：新增 Python IBus 引擎（ibus 官方支持 Python/GI 绑定），作为薄壳——不做识别、不做状态管理。
2. **core 全保留**：识别双引擎、热区、后处理、夜间测试、状态机全部复用。`lvi live` 的协调核心演进为**后台守护服务**（ADR-002 预留的 L1 sidecar 就此落地），暴露本地控制接口（UDS/JSON 或 DBus）：会话开始/结束、partial 事件、final 事件。
3. **数据流**：激活（GNOME 输入源切换或热键）→ 引擎请求 daemon 开会话 → daemon partial 事件 → 引擎 `update_preedit_text`（**光标处内联流式**，取代悬浮窗预览）→ 引擎 `commit_text`（框架保证落点与焦点）。
4. **退役项**：XTest/剪贴板注入、焦点 hack（WM_HINTS）、药丸悬浮窗（其状态显示职能由 preedit 承担）。`TextInjector` 端口保留为 fallback 调试路径，不再是产品路径。
5. 引擎注册位置：`~/.local/share/ibus/component/`（用户级，免 root）。

## 被否决的备选项

- **继续修补 overlay**：注入的失败模式（焦点、追加、错位）源于机制本身，修补是治标。
- **fcitx5 C++ addon**：与用户实际运行的框架不符；C++/ABI 耦合重（第一轮设计曾否决，理由不变）。
- **fcitx5-lua**：同上，框架不匹配。

## 后果

- 正面：行为与一切输入法一致（任何应用、任何光标位置、焦点安全）；剪贴板不再被占用；删除退格算术、焦点 hack、悬浮窗三类易碎件；preedit 流式从"不可能"变"原生"。
- 负面：引入 Python 引擎与 Rust daemon 的进程边界（IPC 新增维护面）；未启用 ibus 的 Linux 用户需一次性配置输入源。
- 与既有决策关系：ADR-001（库优先/三级开放）、ADR-004（协调线程）、ADR-005/012（状态机）、ADR-008/010（热区）全部不变；ADR-011 端口表中 `TextInjector` 标记 fallback，新增 `ImEngine` 端口（IBus 适配器）。

## 验证方式（PoC 优先）

1. **PoC（先行）**：最小 Python IBus 引擎，热键触发后向当前 IC `commit_text("测试文本")`——在 GTK 应用与终端（经 XIM 桥）各验证一次光标位置与焦点安全。PoC 通过才算路线成立。
2. daemon 控制接口：会话事件能驱动 preedit 更新与 commit。
3. 端到端：说一段话 → preedit 流式 → commit 落在光标处，含"已有内容追加"与"中途切换窗口"两个曾失败场景。
