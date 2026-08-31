//! egui 悬浮状态窗（ADR-006：egui 只渲染状态快照，不拥有状态）。
//!
//! 形态：屏幕底部长条、无边框、置顶、半透明——录音电平条 + 草稿实时预览 +
//! 状态提示 + 开始/取消按钮。关闭窗口 = 发送 Exit 给协调线程。

use crate::live::{Phase, UiCmd, UiState};
use crossbeam_channel::Sender;
use std::sync::{Arc, Mutex};

pub fn run_overlay(
    state: Arc<Mutex<UiState>>,
    cmd_tx: Sender<UiCmd>,
) -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_always_on_top()
            .with_decorations(false)
            .with_resizable(false)
            .with_transparent(true)
            .with_inner_size([720.0, 120.0])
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
            }))
        }),
    )
    .map_err(|e| format!("GUI 启动失败: {e}"))
}

/// egui 默认字体缺 CJK——加载系统中文字体（Noto CJK 常见路径）。
fn load_cjk_font(cc: &eframe::CreationContext<'_>) {
    const CANDIDATES: &[&str] = &[
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    ];
    let bytes = CANDIDATES
        .iter()
        .find_map(|p| std::fs::read(p).ok());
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
}

impl OverlayApp {
    fn send(&self, cmd: UiCmd) {
        let _ = self.cmd_tx.send(cmd);
    }
}

impl eframe::App for OverlayApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let snap = self.state.lock().expect("ui state").clone();

        // 跟随光标：录音启动时协调线程给出目标位置，此处应用一次
        if snap.window_pos != self.applied_pos {
            self.applied_pos = snap.window_pos;
            if let Some((x, y)) = snap.window_pos {
                let px = ((x + 28).max(8)) as f32;
                let py = ((y - 150).max(8)) as f32;
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::Pos2::new(px, py)));
            }
        }

        // 状态颜色与提示
        let (dot, dot_color) = match snap.phase {
            Phase::Idle => ("○", egui::Color32::GRAY),
            Phase::Recording => ("●", egui::Color32::RED),
            Phase::Optimizing => ("◐", egui::Color32::from_rgb(230, 160, 0)),
        };

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(egui::Color32::from_rgba_unmultiplied(24, 24, 28, 235))
                    .corner_radius(12.0)
                    .inner_margin(12.0),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(dot).size(22.0).color(dot_color));
                    ui.vertical(|ui| {
                        // 第一行：状态提示 + 计时
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(&snap.hint)
                                    .size(13.0)
                                    .color(egui::Color32::from_rgb(200, 200, 210)),
                            );
                            if let Some(t) = snap.started_at {
                                if snap.phase == Phase::Recording {
                                    ui.label(
                                        egui::RichText::new(format!("{:.1}s", t.elapsed().as_secs_f32()))
                                            .size(13.0)
                                            .color(egui::Color32::LIGHT_RED),
                                    );
                                }
                            }
                        });
                        // 录音电平条
                        if snap.phase == Phase::Recording {
                            let bar = egui::ProgressBar::new(snap.level.clamp(0.0, 1.0))
                                .desired_height(4.0)
                                .text("");
                            ui.add(bar);
                        }
                        // 草稿/终稿预览
                        let text = if snap.draft.is_empty() {
                            "…".to_string()
                        } else {
                            snap.draft.clone()
                        };
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&text).size(15.0).color(egui::Color32::WHITE),
                            )
                            .wrap(),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("✕ 退出").clicked() {
                            self.send(UiCmd::Exit);
                            std::process::exit(0);
                        }
                        match snap.phase {
                            Phase::Idle => {
                                if ui.button("🎙 开始").clicked() {
                                    self.send(UiCmd::Toggle);
                                }
                            }
                            Phase::Recording => {
                                if ui.button("⏹ 提交").clicked() {
                                    self.send(UiCmd::Toggle);
                                }
                                if ui.button("✕ 取消").clicked() {
                                    self.send(UiCmd::Cancel);
                                }
                            }
                            Phase::Optimizing => {}
                        }
                    });
                });
            });

        // 电平条/计时需要连续帧；16ms ≈ 60fps
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
}
