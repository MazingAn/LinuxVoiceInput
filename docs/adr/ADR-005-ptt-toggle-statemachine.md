# ADR-005 PTT/Toggle 双迁移表与接续语义

状态：已接受（2026-08-31）· 交互主路径（流式草稿/回车提交/整体优化）由 [ADR-012](ADR-012-streaming-draft-commit.md) 增补，本 ADR 的双模式与接续语义仍然有效

## 背景

产品决策：录音热键交互两种模式都支持、可配置（PTT 按住说话 / Toggle 按一下开始再按结束）。VAD 尾静音自动结束在两种模式下都生效。这直接决定状态机形态。

## 决策

**一台状态机，两套迁移表**，模式为运行时配置（切换需重启会话，不做热切换）：

```
Idle → Recording → Finalizing → Transcribing → Injecting → Idle
任何非 Idle 状态：UserCancel / ProviderError(链尽) → 错误提示 → Idle
```

| 事件 | PTT | Toggle |
|---|---|---|
| 热键按下 @ Idle | → Recording | → Recording |
| 热键松开 @ Recording | → Finalizing | 忽略 |
| 热键再按 @ Recording | 忽略 | → Finalizing |
| 尾静音超时 @ Recording | → Finalizing | → Finalizing |
| 热键按下 @ Transcribing | 入队（接续） | 入队（接续） |
| ESC @ 非 Idle | 取消整轮 | 取消整轮 |

**接续语义**：Transcribing/Injecting 期间新触发的录音进入待发队列，当前轮注入完成后自动接续开始——正在识别的句子不被丢弃。队列深度上限 1（只保留最近一次），更早的排队请求被合并放弃。

## 被否决的备选项

- **抢占语义**（新热键取消当前识别立即重录）：响应更"快"，但丢用户已说的话，与"输入法不该吞字"的产品底线冲突。
- **两个独立状态机**：实现重复，接续语义反而要跨机协调，更复杂。

## 后果

- 正面：交互模式差异收敛为数据（迁移表）而非代码分叉；接续语义让"连续口述长文"自然成立。
- 负面：队列是状态机的一部分，取消（ESC）必须同时清队列——迁移表中显式列出，防止漏网。

## 验证方式

- 表驱动测试覆盖两套迁移表全部条目 + 乱序/重复事件；
- 专项测试：Transcribing 中触发热键 → 断言当前轮完成、新段接续、深度上限生效。

## 增补（2026-08-31，ADR-012）

状态机扩展为流式主路径：

```
Idle → Recording(StreamingDraft：流式草稿上屏)
    → [Enter（动态抓键）或热键再按] → Committed(Optimizing：全音频重识别+纠错)
    → Replaced（替换草稿）→ Idle
Recording 中 [ESC] → Cancelled（清除草稿、放弃音频）→ Idle
```

- **VAD 静音事件语义变更**：不再触发 Finalizing 强制结束，仅用于流式分段（自动提交可配置，默认关）——原迁移表中"尾静音超时 @ Recording → Finalizing"条目由 ADR-012 取代；
- 热键语义不变（PTT 按住/松开、Toggle 按一下开始），结束动作统一为"提交"而非"结束录音"；
- 接续语义在流式下的含义：Optimizing 期间再触发热键 → 新一轮 Recording 入队，当前轮替换完成后接续。
