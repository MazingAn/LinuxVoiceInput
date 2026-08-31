# 项目文档地图（按项目流程导读）

> 维护规则：新文档必须落位于下表某个阶段目录；没有流程位置就不新增文档。
> ADR 只增不改（修正以"增补"小节追加）；过程性材料完成后移入 `history/`。
> 架构图以 PNG 入库（导出时嵌入 XML），**不保存 .drawio 源文件**；修改图 = 用 diagrams.net 打开 PNG 编辑后重新导出覆盖。

## 流程与文档对照

| 阶段 | 文档 | 说明 |
|---|---|---|
| **0 · 缘起与调研** | [history/design-dialogue.md](history/design-dialogue.md) | 需求缘起、三轮技术调研（豆包/Seed-ASR 原理、开源 ASR 对标、Rust 生态）、全部设计讨论实录与参考文献。已完成使命，作史料与播客素材 |
| **1 · 架构决策** | [adr/](adr/README.md)（ADR-001~012 + 索引） | 每条决策含背景/被否决备选/后果/验证方式；后续新决策按序号追加 |
| **2 · 架构视图** | [architecture-01-components.png](architecture-01-components.png) · [02-runtime](architecture-02-runtime.png) · [03-hotzone](architecture-03-hotzone.png) · [04-x11-ports](architecture-04-x11-ports.png) | 4 页：组件视图 / 运行时视图 / 热区维护机制 / 信号源端口与 X11 适配器；PNG 内嵌 diagram XML（用 diagrams.net 打开 PNG 即可继续编辑）；随 ADR 变更重新导出 |
| **3 · 落地前评审** | [architecture-review.md](architecture-review.md) | 11 维度终审 + 分级整改清单；P0 已全部闭环，P1/P2 在实施期消化 |
| **4 · 实施** | [research/](research/competitor-interaction.md)（竞品交互调研）+ 仓库 `crates/` | 实施期支撑材料；过程记录以代码注释、测试与 commit 为准，不再新增过程文档 |
| **5 · 发布运维** | （预留）根目录 README 的"实施路线"小节跟踪进度 | 达到发布阶段再立发布说明（CHANGELOG） |

## 快速入口

- 想知道"为什么这么设计" → 对应 ADR
- 想知道"系统长什么样" → architecture.drawio
- 想知道"还有什么没做" → architecture-review.md 的整改清单
- 想知道"当时怎么聊出来的" → history/design-dialogue.md
