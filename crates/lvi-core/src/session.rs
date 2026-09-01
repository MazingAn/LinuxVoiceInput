//! 听写会话状态机（ADR-004 / ADR-005 / ADR-012）。
//!
//! 纯逻辑：`SessionMachine::step` 消费 [`InputEvent`] 产出 [`Command`]，
//! 不持有 I/O、不含时钟——协调线程把它接在事件总线之后（ADR-004 唯一状态拥有者）。
//!
//! 流式主路径（ADR-012）：
//! `Idle →(热键按下) Recording(StreamingDraft) →(回车/热键再按/PTT松开) Optimizing
//!   →(优化结果) Idle+替换`；ESC 取消并清稿；VAD 静音不结束会话。
//! PTT / Toggle 双迁移表差异仅两行：PTT 的 `HotkeyUp` 提交；Toggle 的第二次
//! `HotkeyDown` 提交。接续队列深度 1（ADR-005 增补）。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    /// 按住说话，松开提交。
    PushToTalk,
    /// 按一下开始，再按提交。
    Toggle,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionState {
    Idle,
    /// 流式草稿进行中，`draft` 为已上屏草稿累计。
    Recording { draft: String },
    /// 已提交，整体优化中（ADR-012）。
    Optimizing { draft: String },
}

#[derive(Debug, Clone)]
pub enum InputEvent {
    HotkeyDown,
    HotkeyUp,
    /// 回车提交（听写期间动态抓键，ADR-012）；与热键再按等效。
    Commit,
    Cancel,
    /// 伪/真流式：一个语音段的识别草稿到达。
    PartialText { text: String },
    /// 整体优化完成（全音频重识别 + 上下文 + 纠错）。
    FinalText { text: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    StartCapture,
    StopCapture,
    /// 草稿增量上屏（流式注入）。
    AppendDraft { text: String },
    /// 用最终文本替换当前草稿（注入器负责退格清除，ADR-012 主模式 A）。
    ReplaceDraft { draft: String, final_text: String },
    /// 取消：清除已上屏草稿（ESC）。
    ClearDraft { draft: String },
    /// 触发整体优化（对整轮音频重识别）。
    RunOptimization,
}

#[derive(Debug)]
pub struct SessionMachine {
    mode: Mode,
    state: SessionState,
    /// 接续队列（深度 1，ADR-005）：Optimizing 期间的热键按下记为待启动。
    pending_start: bool,
}

impl SessionMachine {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            state: SessionState::Idle,
            pending_start: false,
        }
    }

    pub fn state(&self) -> &SessionState {
        &self.state
    }

    pub fn step(&mut self, ev: InputEvent) -> Vec<Command> {
        match (self.state.clone(), self.mode, ev) {
            // ---- Idle：任何模式，热键按下即开始录音 ----
            (SessionState::Idle, _, InputEvent::HotkeyDown) => {
                self.state = SessionState::Recording { draft: String::new() };
                vec![Command::StartCapture]
            }
            (SessionState::Idle, _, InputEvent::HotkeyUp | InputEvent::Commit) => vec![],

            // ---- Recording：流式草稿 ----
            (SessionState::Recording { draft }, _, InputEvent::PartialText { text }) => {
                let mut d = draft;
                d.push_str(&text);
                self.state = SessionState::Recording { draft: d.clone() };
                vec![Command::AppendDraft { text }]
            }

            // Recording → 提交：Toggle=再按/回车；PTT=松开/回车（ADR-005 增补表）
            (rec @ SessionState::Recording { .. }, Mode::Toggle, InputEvent::HotkeyDown)
            | (rec @ SessionState::Recording { .. }, _, InputEvent::Commit) => {
                let SessionState::Recording { draft } = rec else { unreachable!() };
                self.state = SessionState::Optimizing { draft };
                vec![Command::StopCapture, Command::RunOptimization]
            }
            (rec @ SessionState::Recording { .. }, Mode::PushToTalk, InputEvent::HotkeyUp) => {
                let SessionState::Recording { draft } = rec else { unreachable!() };
                self.state = SessionState::Optimizing { draft };
                vec![Command::StopCapture, Command::RunOptimization]
            }
            (SessionState::Recording { draft }, _, InputEvent::HotkeyUp) => {
                let _ = draft; // Toggle 模式松开忽略（ADR-005）
                vec![]
            }

            // ---- Recording：取消（ESC）——清稿 + 停采集 ----
            (SessionState::Recording { draft }, _, InputEvent::Cancel) => {
                self.state = SessionState::Idle;
                vec![Command::StopCapture, Command::ClearDraft { draft }]
            }

            // ---- Optimizing：优化结果 → 替换；若有待启动则接续（深度 1）----
            (SessionState::Optimizing { draft }, _, InputEvent::FinalText { text }) => {
                self.state = SessionState::Idle;
                let mut cmds = vec![Command::ReplaceDraft {
                    draft: draft.clone(),
                    final_text: text,
                }];
                if self.pending_start {
                    self.pending_start = false;
                    self.state = SessionState::Recording { draft: String::new() };
                    cmds.push(Command::StartCapture);
                }
                cmds
            }
            // Optimizing 期间热键：入队（深度 1，多余忽略）
            (SessionState::Optimizing { .. }, _, InputEvent::HotkeyDown) => {
                self.pending_start = true;
                vec![]
            }
            (SessionState::Optimizing { .. }, _, InputEvent::HotkeyUp | InputEvent::Commit) => vec![],
            // Optimizing 期间取消：放弃结果（草稿保留——替换未发生，无从清除）
            (SessionState::Optimizing { .. }, _, InputEvent::Cancel) => {
                self.pending_start = false; // 取消即作废接续意图，防幽灵开麦
                self.state = SessionState::Idle;
                vec![]
            }

            // PartialText/FinalText 在错误状态到达：忽略（管线乱序防护）
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmds_of(m: &mut SessionMachine, evs: Vec<InputEvent>) -> Vec<Vec<Command>> {
        evs.into_iter().map(|e| m.step(e)).collect()
    }

    #[test]
    fn toggle_完整流() {
        let mut m = SessionMachine::new(Mode::Toggle);
        assert_eq!(m.step(InputEvent::HotkeyDown), vec![Command::StartCapture]);
        let c = m.step(InputEvent::PartialText { text: "你好".into() });
        assert_eq!(c, vec![Command::AppendDraft { text: "你好".into() }]);
        let c = m.step(InputEvent::PartialText { text: "世界".into() });
        assert_eq!(c, vec![Command::AppendDraft { text: "世界".into() }]);
        // 再按 = 提交
        let c = m.step(InputEvent::HotkeyDown);
        assert_eq!(c, vec![Command::StopCapture, Command::RunOptimization]);
        assert_eq!(
            m.state(),
            &SessionState::Optimizing {
                draft: "你好世界".into()
            }
        );
        let c = m.step(InputEvent::FinalText { text: "你好，世界。".into() });
        assert_eq!(
            c,
            vec![Command::ReplaceDraft {
                draft: "你好世界".into(),
                final_text: "你好，世界。".into()
            }]
        );
        assert_eq!(m.state(), &SessionState::Idle);
    }

    #[test]
    fn ptt_松开即提交_toggle松开忽略() {
        let mut p = SessionMachine::new(Mode::PushToTalk);
        let _ = p.step(InputEvent::HotkeyDown);
        let c = p.step(InputEvent::HotkeyUp);
        assert_eq!(c, vec![Command::StopCapture, Command::RunOptimization]);

        let mut t = SessionMachine::new(Mode::Toggle);
        let _ = t.step(InputEvent::HotkeyDown);
        assert_eq!(t.step(InputEvent::HotkeyUp), vec![]);
        assert_eq!(t.state(), &SessionState::Recording { draft: String::new() });
    }

    #[test]
    fn esc取消_清稿回idle() {
        let mut m = SessionMachine::new(Mode::Toggle);
        let _ = m.step(InputEvent::HotkeyDown);
        let _ = m.step(InputEvent::PartialText { text: "草稿".into() });
        let c = m.step(InputEvent::Cancel);
        assert_eq!(
            c,
            vec![
                Command::StopCapture,
                Command::ClearDraft {
                    draft: "草稿".into()
                }
            ]
        );
        assert_eq!(m.state(), &SessionState::Idle);
    }

    #[test]
    fn 接续队列_深度1() {
        let mut m = SessionMachine::new(Mode::Toggle);
        let _ = m.step(InputEvent::HotkeyDown);
        let _ = m.step(InputEvent::HotkeyDown); // 提交 → Optimizing
        let _ = m.step(InputEvent::HotkeyDown); // 入队
        let _ = m.step(InputEvent::HotkeyDown); // 深度上限，合并
        let c = m.step(InputEvent::FinalText { text: "最终".into() });
        assert_eq!(
            c,
            vec![
                Command::ReplaceDraft {
                    draft: String::new(),
                    final_text: "最终".into()
                },
                Command::StartCapture,
            ]
        );
        assert_eq!(m.state(), &SessionState::Recording { draft: String::new() });
    }

    #[test]
    fn 乱序事件被忽略() {
        let mut m = SessionMachine::new(Mode::Toggle);
        assert_eq!(
            m.step(InputEvent::FinalText { text: "x".into() }),
            vec![]
        );
        assert_eq!(m.step(InputEvent::Commit), vec![]);
    }
}
