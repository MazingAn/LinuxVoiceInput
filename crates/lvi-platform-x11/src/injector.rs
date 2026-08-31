//! 文本注入（ADR-011 TextInjector 端口的 X11 适配）。
//!
//! 注入策略（实测修正）：**一律走剪贴板粘贴通道**。此前用 enigo 逐字模拟
//! 按键，会被目标应用的输入法（fcitx5 等）当作拼音按键拦截——调起候选窗、
//! 产生错字。粘贴不经过输入法组合态，对中文/英文/符号都稳定。
//! 剪贴板写入用 xclip；粘贴用 enigo XTest 发 Ctrl+V。
//! 非线程安全：注入统一在协调线程执行（ADR-004）。

use std::io::Write;
use std::process::{Command, Stdio};

pub struct TextInjectorX11 {
    inner: enigo::Enigo,
}

impl TextInjectorX11 {
    pub fn new() -> Result<Self, String> {
        let inner = enigo::Enigo::new(&enigo::Settings::default())
            .map_err(|e| format!("Enigo 初始化失败: {e}"))?;
        Ok(Self { inner })
    }

    fn set_clipboard(text: &str) -> Result<(), String> {
        let mut child = Command::new("xclip")
            .args(["-selection", "clipboard", "-in"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .map_err(|e| format!("xclip 启动失败（请安装 xclip）: {e}"))?;
        child
            .stdin
            .take()
            .ok_or("xclip 无 stdin")?
            .write_all(text.as_bytes())
            .map_err(|e| format!("写剪贴板失败: {e}"))?;
        let status = child.wait().map_err(|e| format!("{e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err("xclip 退出异常".into())
        }
    }

    fn paste(&mut self) -> Result<(), String> {
        use enigo::{Direction, Keyboard};
        self.inner.key(enigo::Key::Control, Direction::Press).map_err(|e| e.to_string())?;
        let r = self.inner.key(enigo::Key::Unicode('v'), Direction::Click);
        let _ = self.inner.key(enigo::Key::Control, Direction::Release);
        r.map_err(|e| format!("粘贴按键失败: {e}"))
    }

    fn backspace(&mut self, n: usize) -> Result<(), String> {
        use enigo::{Direction, Keyboard};
        for _ in 0..n {
            self.inner
                .key(enigo::Key::Backspace, Direction::Click)
                .map_err(|e| format!("退格失败: {e}"))?;
        }
        Ok(())
    }

    /// 流式草稿增量：写剪贴板 + 粘贴（不经输入法）。
    pub fn append_draft(&mut self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        Self::set_clipboard(text)?;
        self.paste()
    }

    /// 用最终文本替换当前草稿；diff 为零时跳过（ADR-012 增强 C）。
    pub fn replace_draft(&mut self, draft: &str, final_text: &str) -> Result<(), String> {
        if draft == final_text {
            return Ok(());
        }
        self.backspace(draft.chars().count())?;
        self.append_draft(final_text)
    }

    /// 取消：清除已上屏草稿。
    pub fn clear_draft(&mut self, draft: &str) -> Result<(), String> {
        self.replace_draft(draft, "")
    }
}
