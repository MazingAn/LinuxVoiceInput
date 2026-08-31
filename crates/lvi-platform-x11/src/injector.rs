//! 文本注入（ADR-011 TextInjector 端口的 X11 适配，enigo x11rb 纯 Rust XTest）。
//! 非线程安全：注入统一在协调线程执行（ADR-004）。

use enigo::{Direction, Keyboard};

pub struct TextInjectorX11 {
    inner: enigo::Enigo,
}

impl TextInjectorX11 {
    pub fn new() -> Result<Self, String> {
        let inner = enigo::Enigo::new(&enigo::Settings::default())
            .map_err(|e| format!("Enigo 初始化失败: {e}"))?;
        Ok(Self { inner })
    }

    /// 流式草稿增量：模拟按键上屏（ADR-012 主模式 A）。
    pub fn append_draft(&mut self, text: &str) -> Result<(), String> {
        self.inner
            .text(text)
            .map_err(|e| format!("草稿注入失败: {e}"))
    }

    /// 用最终文本替换当前草稿；diff 为零时跳过，不惊动焦点应用（ADR-012 增强 C）。
    pub fn replace_draft(&mut self, draft: &str, final_text: &str) -> Result<(), String> {
        if draft == final_text {
            return Ok(());
        }
        for _ in 0..draft.chars().count() {
            self.inner
                .key(enigo::Key::Backspace, Direction::Click)
                .map_err(|e| format!("退格失败: {e}"))?;
        }
        self.inner
            .text(final_text)
            .map_err(|e| format!("替换注入失败: {e}"))
    }

    /// 取消：清除已上屏草稿（ADR-012 ESC 语义）。
    pub fn clear_draft(&mut self, draft: &str) -> Result<(), String> {
        self.replace_draft(draft, "")
    }
}
