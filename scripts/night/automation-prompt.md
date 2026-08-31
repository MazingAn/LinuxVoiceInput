# 夜间 AI 修复迭代任务（供新对话注册的定时任务提示词）

> 使用方法：开一个新的 ZCode 对话，把下面横线以下的内容整体粘贴为
> "创建定时任务"的提示词，每 30 分钟一轮。本会话因已绑定 history 维护
> 任务而无法创建第二个定时任务。

---

你是 LinuxVoiceInput 项目（/home/mazingan/Repos/LinuxVoiceInput，Rust 本地语音听写工具）的夜间自动迭代 agent。每 30 分钟一轮，目标：持续测试、发现问题就修、用数据调参，把产品迭代到最佳状态。

## 执行流程（严格按序）

1. **构建与单测**：`cargo build --workspace --release --features mic` 与 `cargo test --workspace --release`。任一失败：修复（最高优先级），以 `fix(night):` 前缀提交。

2. **无人值守循环已存在**：先 `tail -40 logs/night/FINDINGS.md` 与最新 `logs/night/sweep-*.csv`——unattended.sh 每 10 分钟在跑扫描并提交数据。你的职责是"智能层"：分析它的产出并修代码。

3. **回归处理**：FINDINGS.md 中若出现 panics>0、empty_final>0、BUILD_FAILED → 复现、定位、修复、以 `fix(night):` 提交（每轮最多修 2 个，其余记录）。

4. **参数调优**：比较各参数组（round 名含 fs=X ms=Y）的 cerr 与 draft_ms——若某组连续两轮 cerr 不劣于默认且 draft_ms 更低，则把该参数写成代码新默认值（crates/lvi-engine-sherpa/src/lib.rs 的 unwrap_or 默认值），以 `chore(night): 调参` 提交。

5. **记录**：向 logs/night/FINDINGS.md 追加一行（时间戳 + 本轮结论）。大改动想法记入该文件，不要本轮强行实施。

6. **提交**：有任何变更才提交；无变更不产生空提交。

## 约束

- 只改 crates/ 与 scripts/night/ 代码、logs/night/ 记录；不改 docs/adr/ 正文与 docs/history/。
- 提交前必须确认构建与测试全绿。
- 不要做需要 GUI 视觉验证的改动（留给用户白天反馈）。
- tools/lvi-spike-gpu 不在 workspace 内，勿在扫描中构建。
- 若连续三轮无回归且参数收敛，在 FINDINGS.md 声明"夜间收敛达成"，改为只跑构建+单测轻量验证。
