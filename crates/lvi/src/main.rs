//! # lvi —— 应用壳（ADR-001）
//!
//! 薄壳：组装 lvi-core 与 lvi-platform-x11，持有 GUI（eframe/egui，ADR-006）与
//! 托盘（ksni）。本 crate 不承载领域逻辑。
//!
//! 当前状态：骨架。实施自第 0 步 CPU spike 起（见 README 实施路线）。

fn main() {
    println!(
        "lvi {} — 骨架已就绪，实施未开始（见 docs/README.md 项目流程）",
        env!("CARGO_PKG_VERSION")
    );
}
