//! egui 悬浮状态窗（ADR-006：egui 只渲染状态快照，不拥有状态）。
//!
//! 形态：对标 Mac 豆包输入法的**紧凑药丸**（约 216×52）——
//! - 闲置完全隐藏；热键激活后在光标旁出现
//! - 录音：红色脉冲圆点 + 实时电平条；**草稿不进面板**（草稿直接打在
//!   目标应用光标处，那里才是它该在的位置），点击药丸=提交，右侧小 ✕=取消
//! - 优化：spinner +「润色中」；结束显示 ✓ 约 0.9 秒后隐藏
//! - 非激活面板（WM_HINTS input=false）：点击不夺焦点
//!
//! 交互极简原则：面板上没有说明文字、没有大按钮；生命周期归热键/托盘。

use crate::live::{Phase, UiCmd, UiState};
use crossbeam_channel::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub fn run_overlay(
    state: Arc<Mutex<UiState>>,
    cmd_tx: Sender<UiCmd>,
) -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("lvi-overlay")
            .with_always_on_top()
            .with_decorations(false)
            .with_resizable(false)
            .with_transparent(true)
            .with_visible(false)
            .with_inner_size([216.0, 52.0])
            .with_window_level(egui::WindowLevel::AlwaysOnTop),
        ..Default::default()
    };
    eframe::run_native(
        "lvi-overlay",
        options,
        Box::new(|cc| {
            load_cjk_font(cc);
            Ok(Box::new(OverlayApp {
                state,
                cmd_tx,
                applied_pos: None,
                shown: false,
                non_activating_done: false,
                idle_since: None,
                started: Instant::now(),
            }))
        }),
    )
    .map_err(|e| format!("GUI 启动失败: {e}"))
}

/// egui 默认字体缺 CJK——加载系统中文字体（仅「润色中」「已上屏」几个字需要）。
fn load_cjk_font(cc: &eframe::CreationContext<'_>) {
    const CANDIDATES: &[&str] = &[
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    ];
    let bytes = CANDIDATES.iter().find_map(|p| std::fs::read(p).ok());
    let Some(bytes) = bytes else { return };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "cjk".into(),
        std::sync::Arc::new(egui::FontData::from_owned(bytes)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        if let Some(f) = fonts.families.get_mut(&family) {
            f.push("cjk".into());
        }
    }
    cc.egui_ctx.set_fonts(fonts);
}

struct OverlayApp {
    state: Arc<Mutex<UiState>>,
    cmd_tx: Sender<UiCmd>,
    applied_pos: Option<(i32, i32)>,
    shown: bool,
    non_activating_done: bool,
    idle_since: Option<Instant>,
    started: Instant,
}

impl OverlayApp {
    fn send(&self, cmd: UiCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    fn set_visible(&mut self, ctx: &egui::Context, visible: bool) {
        if self.shown == visible {
            return;
        }
        self.shown = visible;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(visible));
        if visible && !self.non_activating_done {
            // 非激活面板：点击不夺焦点，粘贴始终打在用户目标应用。
            if lvi_platform_x11::wm::set_non_activating("lvi-overlay") {
                self.non_activating_done = true;
            }
        }
    }
}

impl eframe::App for OverlayApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let snap = self.state.lock().expect("ui state").clone();
        let now = self.started.elapsed().as_secs_f32();

        // 显隐：非 Idle 立即出现；Idle 约 0.9s 后隐藏（让人看到 ✓）。
        let want_shown = match snap.phase {
            Phase::Idle => match self.idle_since {
                Some(t) => t.elapsed() < Duration::from_millis(900),
                None => {
                    self.idle_since = Some(Instant::now());
                    true
                }
            },
            _ => {
                self.idle_since = None;
                true
            }
        };
        self.set_visible(ctx, want_shown);

        // 跟随光标：录音启动时给出位置，显示时应用一次。
        if snap.window_pos != self.applied_pos {
            self.applied_pos = snap.window_pos;
            if let (Some((x, y)), true) = (snap.window_pos, self.shown) {
                let px = ((x + 16).max(8)) as f32;
                let py = ((y - 76).max(8)) as f32;
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::Pos2::new(
                    px, py,
                )));
            }
        }

        if !self.shown {
            ctx.request_repaint_after(Duration::from_millis(150));
            return;
        }

        // ---- 药丸本体 ----
        let bg = egui::Color32::from_rgba_unmultiplied(26, 26, 30, 242);
        egui::CentralPanel::default()
            .frame(egui::Frame::new())
            .show(ctx, |ui| {
                let pill = ui.allocate_response(
                    egui::vec2(ui.available_width(), 52.0),
                    egui::Sense::click(),
                );
                let pill_rect = pill.rect;
                let frame = egui::Frame::new()
                    .fill(bg)
                    .corner_radius(26.0)
                    .stroke(egui::Stroke::new(
                        1.0_f32,
                        egui::Color32::from_rgba_unmultiplied(255, 255, 255, 28),
                    ));
                let _ = frame.paint(pill_rect);

                let center_y = pill_rect.center().y;
                let mut x = pill_rect.left() + 16.0;

                match snap.phase {
                    Phase::Recording => {
                        let painter = ui.painter().clone();
                        // 脉冲红点
                        let pulse = 0.5 + 0.5 * (now * std::f32::consts::TAU * 1.2).sin();
                        painter.circle_filled(
                            egui::pos2(x + 7.0, center_y),
                            6.5 + 1.5 * pulse,
                            egui::Color32::from_rgb(235, 70, 70),
                        );
                        x += 24.0;
                        // 电平波形：7 根竖条随电平起伏
                        let level = snap.level.clamp(0.02, 1.0);
                        for i in 0..7 {
                            let h = 4.0_f32
                                + 16.0 * level
                                    * (0.55 + 0.45 * (now * 6.0 + i as f32 * 1.1).sin().abs());
                            let cx = x + i as f32 * 7.0;
                            painter.line_segment(
                                [
                                    egui::pos2(cx, center_y - h / 2.0),
                                    egui::pos2(cx, center_y + h / 2.0),
                                ],
                                egui::Stroke::new(2.5_f32, egui::Color32::from_rgb(120, 200, 255)),
                            );
                        }
                        x += 7.0 * 7.0 + 4.0;
                        // 秒数（轻量）
                        if let Some(t) = snap.started_at {
                            painter.text(
                                egui::pos2(x, center_y),
                                egui::Align2::LEFT_CENTER,
                                format!("{:.0}s", t.elapsed().as_secs_f32()),
                                egui::FontId::proportional(13.0),
                                egui::Color32::from_rgb(170, 170, 182),
                            );
                        }
                        // 右侧 ✕ = 取消
                        let xrect = egui::Rect::from_center_size(
                            egui::pos2(pill_rect.right() - 20.0, center_y),
                            egui::vec2(22.0, 30.0),
                        );
                        let xresp = ui.allocate_rect(xrect, egui::Sense::click());
                        painter.text(
                            xrect.center(),
                            egui::Align2::CENTER_CENTER,
                            "✕",
                            egui::FontId::proportional(13.0),
                            if xresp.hovered() {
                                egui::Color32::WHITE
                            } else {
                                egui::Color32::from_rgb(130, 130, 140)
                            },
                        );
                        if xresp.clicked() {
                            self.send(UiCmd::Cancel);
                        }
                        // 点击药丸其余部分 = 提交
                        if pill.clicked() {
                            self.send(UiCmd::Toggle);
                        }
                    }
                    Phase::Optimizing => {
                        let painter = ui.painter().clone();
                        ui.put(
                            egui::Rect::from_center_size(
                                egui::pos2(x + 10.0, center_y),
                                egui::vec2(20.0, 20.0),
                            ),
                            egui::Spinner::new().size(18.0),
                        );
                        painter.text(
                            egui::pos2(x + 30.0, center_y),
                            egui::Align2::LEFT_CENTER,
                            "润色中…",
                            egui::FontId::proportional(14.0),
                            egui::Color32::from_rgb(200, 200, 210),
                        );
                    }
                    Phase::Idle => {
                        let painter = ui.painter().clone();
                        painter.circle_filled(
                            egui::pos2(x + 8.0, center_y),
                            8.0,
                            egui::Color32::from_rgb(80, 190, 120),
                        );
                        painter.text(
                            egui::pos2(x + 8.0, center_y),
                            egui::Align2::CENTER_CENTER,
                            "✓",
                            egui::FontId::proportional(11.0),
                            egui::Color32::WHITE,
                        );
                        painter.text(
                            egui::pos2(x + 26.0, center_y),
                            egui::Align2::LEFT_CENTER,
                            "已上屏",
                            egui::FontId::proportional(14.0),
                            egui::Color32::from_rgb(200, 200, 210),
                        );
                    }
                }
            });

        // 活跃期 60fps（脉冲/电平/秒数）
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}
