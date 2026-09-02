//! 定位：听写会话状态机——用户交互语义的唯一权威定义。
//!
//! 功能：消费 [`InputEvent`] 产出 [`Command`]；主路径
//! `Idle → Recording → Optimizing → Idle(+替换)`，支持 PTT 与 Toggle 两种
//! 激活语义、Esc 取消清稿、Optimizing 期间深度 1 的接续队列。
//!
//! 设计原则：纯函数迁移——不持有 I/O、不含时钟；错误状态下的事件一律
//! 忽略（乱序防护）；协调线程是唯一状态拥有者，状态机可独立单测。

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
    /// 已提交，整体优化中。
    Optimizing { draft: String },
}

#[derive(Debug, Clone)]
pub enum InputEvent {
    HotkeyDown,
    HotkeyUp,
    /// 回车提交（听写期间由输入法拦截回车产生）；与热键再按等效。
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
    /// 用最终文本替换当前草稿（注入器负责退格清除旧稿）。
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
    /// 接续队列（深度 1）：Optimizing 期间的热键按下记为待启动。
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

            // Recording → 提交：Toggle=再按/回车；PTT=松开/回车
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
                let _ = draft; // Toggle 模式松开忽略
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
    fn toggle_full_flow() {
        let mut m = SessionMachine::new(Mode::Toggle);
        assert_eq!(m.step(InputEvent::HotkeyDown), vec![Command::StartCapture]);
        let c = m.step(InputEvent::PartialText { text: "hello".into() });
        assert_eq!(c, vec![Command::AppendDraft { text: "hello".into() }]);
        let c = m.step(InputEvent::PartialText { text: "world".into() });
        assert_eq!(c, vec![Command::AppendDraft { text: "world".into() }]);
        // 再按 = 提交
        let c = m.step(InputEvent::HotkeyDown);
        assert_eq!(c, vec![Command::StopCapture, Command::RunOptimization]);
        assert_eq!(
            m.state(),
            &SessionState::Optimizing {
                draft: "helloworld".into()
            }
        );
        let c = m.step(InputEvent::FinalText { text: "hello, world.".into() });
        assert_eq!(
            c,
            vec![Command::ReplaceDraft {
                draft: "helloworld".into(),
                final_text: "hello, world.".into()
            }]
        );
        assert_eq!(m.state(), &SessionState::Idle);
    }

    #[test]
    fn ptt_release_commits_toggle_ignores_release() {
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
    fn esc_cancels_and_clears() {
        let mut m = SessionMachine::new(Mode::Toggle);
        let _ = m.step(InputEvent::HotkeyDown);
        let _ = m.step(InputEvent::PartialText { text: "draft".into() });
        let c = m.step(InputEvent::Cancel);
        assert_eq!(
            c,
            vec![
                Command::StopCapture,
                Command::ClearDraft {
                    draft: "draft".into()
                }
            ]
        );
        assert_eq!(m.state(), &SessionState::Idle);
    }

    #[test]
    fn continuation_queue_depth_1() {
        let mut m = SessionMachine::new(Mode::Toggle);
        let _ = m.step(InputEvent::HotkeyDown);
        let _ = m.step(InputEvent::HotkeyDown); // 提交 → Optimizing
        let _ = m.step(InputEvent::HotkeyDown); // 入队
        let _ = m.step(InputEvent::HotkeyDown); // 深度上限，合并
        let c = m.step(InputEvent::FinalText { text: "final".into() });
        assert_eq!(
            c,
            vec![
                Command::ReplaceDraft {
                    draft: String::new(),
                    final_text: "final".into()
                },
                Command::StartCapture,
            ]
        );
        assert_eq!(m.state(), &SessionState::Recording { draft: String::new() });
    }

    #[test]
    fn out_of_order_events_ignored() {
        let mut m = SessionMachine::new(Mode::Toggle);
        assert_eq!(
            m.step(InputEvent::FinalText { text: "x".into() }),
            vec![]
        );
        assert_eq!(m.step(InputEvent::Commit), vec![]);
    }
}
