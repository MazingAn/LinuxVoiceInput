//! egui 悬浮状态窗（ADR-006：egui 只渲染状态快照，不拥有状态）。
//!
//! 形态对标 Mac 豆包输入法的语音面板：
//! - **闲置时完全隐藏**；热键/GUI 激活后**在光标旁出现**
//! - 永远置顶；通过 WM_HINTS input=false 成为"非激活面板"——
//!   点击按钮不夺焦点，粘贴始终打在用户的目标应用里
//! - 录音电平条 + 草稿实时预览 + 状态提示 + 提交/取消按钮
//! - 结束后延迟约 1 秒隐藏（让人看到终稿），回到完全隐藏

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
            .with_visible(false) // 闲置隐藏：首次 phase 离开 Idle 时显示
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
                shown: false,
                non_activating_done: false,
                idle_since: None,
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
    /// 悬浮窗当前是否显示。
    shown: bool,
    /// 非激活面板（WM_HINTS input=false）是否已设置。
    non_activating_done: bool,
    /// 进入 Idle 的时刻（延迟隐藏用）；None = 非 Idle。
    idle_since: Option<Instant>,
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
        if visible {
            // 非激活面板（X11 WM_HINTS input=false）：点击本窗也不夺焦点，
            // 键盘焦点留在用户目标应用，粘贴才打得进去。须在显示前设置。
            if !self.non_activating_done
                && lvi_platform_x11::wm::set_non_activating("lvi-overlay")
            {
                self.non_activating_done = true;
            }
        }
    }
}

impl eframe::App for OverlayApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let snap = self.state.lock().expect("ui state").clone();

        // 显隐策略：非 Idle 立即出现；Idle 后延迟 ~1s 隐藏（让人看到终稿提示）。
        let want_shown = match snap.phase {
            Phase::Idle => match self.idle_since {
                Some(t) => t.elapsed() < Duration::from_millis(1000),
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

        // 跟随光标：录音启动时协调线程给出目标位置，此处应用一次
        if snap.window_pos != self.applied_pos {
            self.applied_pos = snap.window_pos;
            if let (Some((x, y)), true) = (snap.window_pos, self.shown) {
                let px = ((x + 28).max(8)) as f32;
                let py = ((y - 150).max(8)) as f32;
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::Pos2::new(
                    px, py,
                )));
            }
        }

        if !self.shown {
            // 隐藏期间低频轮询即可（等下一次激活）。
            ctx.request_repaint_after(Duration::from_millis(150));
            return;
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
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(&snap.hint)
                                    .size(13.0)
                                    .color(egui::Color32::from_rgb(200, 200, 210)),
                            );
                            if let Some(t) = snap.started_at {
                                if snap.phase == Phase::Recording {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{:.1}s",
                                            t.elapsed().as_secs_f32()
                                        ))
                                        .size(13.0)
                                        .color(egui::Color32::LIGHT_RED),
                                    );
                                }
                            }
                        });
                        if snap.phase == Phase::Recording {
                            let bar = egui::ProgressBar::new(snap.level.clamp(0.0, 1.0))
                                .desired_height(4.0)
                                .text("");
                            ui.add(bar);
                        }
                        let text = if snap.draft.is_empty() {
                            "…".to_string()
                        } else {
                            snap.draft.clone()
                        };
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&text)
                                    .size(15.0)
                                    .color(egui::Color32::WHITE),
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

        // 活跃期 60fps（电平条/计时）；Idle 显示的 1 秒内同样保持流畅。
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}
