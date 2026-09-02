//! 定位：录音/润色状态的顶层指示组件（药丸），非窗口级 GUI。
//!
//! 功能：脉冲红点、实时电平条、润色 spinner；点击主体=开始/提交，✕=取消。
//!
//! 设计原则：override-redirect 让窗口管理器完全不管理——永不夺焦点、
//! 永不被压栈（fcitx5/ibus 候选窗同款机制），焦点始终留在用户目标应用；
//! 渲染为 tiny-skia 软缓冲 → XPutImage，无字体无依赖。

use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ColormapAlloc, ConnectionExt, CreateGCAux, CreateWindowAux, EventMask,
    VisualClass, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;

const PILL_W: i32 = 112;
const PILL_H: i32 = 30;
const RADIUS: i32 = 15;
/// 右侧 ✕ 命中区宽度（点击 = 取消会话）
const X_ZONE: i32 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PillPhase {
    Hidden,
    Recording,
    Optimizing,
}

#[derive(Debug)]
pub enum PillEvent {
    /// 点击药丸主体：录音中=提交；空闲=开始
    Toggle,
    /// 点击 ✕：取消
    Cancel,
}

fn draw_x(px: &mut tiny_skia::Pixmap, cx: f32, cy: f32) {
    let a = 3.2;
    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(cx - a, cy - a);
    pb.line_to(cx + a, cy + a);
    pb.move_to(cx - a, cy + a);
    pb.line_to(cx + a, cy - a);
    if let Some(path) = pb.finish() {
        let mut paint = tiny_skia::Paint::default();
        paint.set_color_rgba8(168, 168, 176, 235);
        let stroke = tiny_skia::Stroke { width: 1.6, ..Default::default() };
        px.stroke_path(&path, &paint, &stroke, tiny_skia::Transform::identity(), None);
    }
}

fn fill_circle(
    px: &mut tiny_skia::Pixmap,
    cx: f32,
    cy: f32,
    r: f32,
    (r8, g8, b8, a8): (u8, u8, u8, u8),
) {
    let mut paint = tiny_skia::Paint::default();
    paint.set_color_rgba8(r8, g8, b8, a8);
    let path = tiny_skia::PathBuilder::from_circle(cx, cy, r).expect("circle path");
    px.fill_path(
        &path,
        &paint,
        tiny_skia::FillRule::Winding,
        tiny_skia::Transform::identity(),
        None,
    );
}

struct PillState {
    phase: PillPhase,
    level: f32,
    x: i32,
    y: i32,
}

pub struct PillOverlay {
    conn: Arc<RustConnection>,
    screen: usize,
    window: Window,
    gc: u32,
    depth: u8,
    state: Arc<Mutex<PillState>>,
    evt_rx: Receiver<PillEvent>,
    render_clock: Instant,
}

impl PillOverlay {
    /// 创建 override-redirect 组件（初始 unmapped，屏幕外）。失败返回 Err。
    pub fn new() -> Result<Self, String> {
        let (conn, screen_num) = x11rb::connect(None).map_err(|e| format!("X11 connect failed: {e}"))?;
        let conn = Arc::new(conn);
        let root = conn.setup().roots[screen_num].root;

        // 找 32 位 ARGB 视觉（透明合成）；找不到退回默认视觉（无透明）
        let setup = conn.setup();
        let default_visual = setup.roots[screen_num].root_visual;
        let mut argb = None;
        for depth in &setup.roots[screen_num].allowed_depths {
            if depth.depth == 32 {
                for v in &depth.visuals {
                    if v.class == VisualClass::TRUE_COLOR {
                        argb = Some((depth.depth, v.visual_id));
                        break;
                    }
                }
            }
        }
        let (depth, visual_id, has_alpha) = match argb {
            Some((d, v)) => (d, v, true),
            None => (setup.roots[screen_num].root_depth, default_visual, false),
        };

        let colormap = if has_alpha {
            let cm = conn.generate_id().map_err(|e| format!("{e}"))?;
            conn.create_colormap(ColormapAlloc::NONE, cm, root, visual_id)
                .map_err(|e| format!("create colormap failed: {e}"))?;
            Some(cm)
        } else {
            None
        };

        let window = conn.generate_id().map_err(|e| format!("{e}"))?;
        let mut aux = CreateWindowAux::new()
            .override_redirect(1) // 核心：WM 完全不管理，永不夺焦点
            .event_mask(EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE)
            .border_pixel(0);
        if let Some(cm) = colormap {
            aux = aux.colormap(cm);
        }
        conn.create_window(
            depth,
            window,
            root,
            -3000,
            -3000,
            PILL_W as u16,
            PILL_H as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            visual_id,
            &aux,
        )
        .map_err(|e| format!("create window failed: {e}"))?;

        let gc = conn.generate_id().map_err(|e| format!("{e}"))?;
        conn.create_gc(gc, window, &CreateGCAux::new())
            .map_err(|e| format!("{e}"))?;

        let (evt_tx, evt_rx) = std::sync::mpsc::channel::<PillEvent>();
        let state = Arc::new(Mutex::new(PillState {
            phase: PillPhase::Hidden,
            level: 0.0,
            x: -3000,
            y: -3000,
        }));

        // 点击事件线程：✕ 区=取消，其余=提交/开始
        let conn_evt = Arc::clone(&conn);
        std::thread::Builder::new()
            .name("lvi-pill-evt".into())
            .spawn(move || loop {
                let Ok(event) = conn_evt.wait_for_event() else { return };
                use x11rb::protocol::Event as X11Event;
                let X11Event::ButtonPress(ev) = event else { continue };
                // event_x/event_y 本就是相对组件窗口的坐标，直接用
                let rel_x = ev.event_x;
                let evt = if rel_x > (PILL_W - X_ZONE) as i16 {
                    PillEvent::Cancel
                } else {
                    PillEvent::Toggle
                };
                let _ = evt_tx.send(evt);
            })
            .map_err(|e| format!("{e}"))?;

        Ok(Self {
            conn,
            screen: screen_num,
            window,
            gc,
            depth,
            state,
            evt_rx,
            render_clock: Instant::now(),
        })
    }

    /// 显示组件于当前光标旁（跟随光标语义）。
    pub fn show_at_cursor(&self) -> Result<(), String> {
        let root = self.conn.setup().roots[self.screen].root;
        let reply = self
            .conn
            .query_pointer(root)
            .map_err(|e| format!("{e}"))?
            .reply()
            .map_err(|e| format!("{e}"))?;
        let px = ((i32::from(reply.root_x) + 16).max(8)) as i32;
        let py = ((i32::from(reply.root_y) - 76).max(8)) as i32;
        self.show_at(px, py)
    }

    /// 显示组件于「当前屏幕」（指针所在显示器）的底部居中。
    /// RandR 查询显示器几何；无 RandR / 查询失败时退回整屏底部居中。
    pub fn show_bottom_center(&self) -> Result<(), String> {
        const MARGIN: i32 = 32;
        let root = self.conn.setup().roots[self.screen].root;
        let setup = self.conn.setup();
        let screen = &setup.roots[self.screen];
        let ptr = self
            .conn
            .query_pointer(root)
            .map_err(|e| format!("{e}"))?
            .reply()
            .map_err(|e| format!("{e}"))?;
        let (px, py) = (i32::from(ptr.root_x), i32::from(ptr.root_y));

        // 光标落在哪块屏就用哪块屏；找不到（异常指针坐标）退主屏
        let geometry =
            x11rb::protocol::randr::get_monitors(&*self.conn, root, true)
                .ok()
                .and_then(|c| c.reply().ok())
                .and_then(|rep| {
                    rep.monitors
                        .iter()
                        .find(|m| {
                            px >= i32::from(m.x)
                                && px < i32::from(m.x) + i32::from(m.width)
                                && py >= i32::from(m.y)
                                && py < i32::from(m.y) + i32::from(m.height)
                        })
                        .or_else(|| rep.monitors.first())
                        .map(|m| {
                            (
                                i32::from(m.x),
                                i32::from(m.y),
                                i32::from(m.width),
                                i32::from(m.height),
                            )
                        })
                })
                .unwrap_or((
                    0,
                    0,
                    screen.width_in_pixels as i32,
                    screen.height_in_pixels as i32,
                ));
        let (mx, my, mw, mh) = geometry;
        let x = mx + ((mw - PILL_W) / 2).max(0);
        let y = my + mh - PILL_H - MARGIN;
        self.show_at(x, y)
    }

    /// 显示组件并定位（一般传光标旁坐标）。
    pub fn show_at(&self, x: i32, y: i32) -> Result<(), String> {
        {
            let mut st = self.state.lock().unwrap();
            st.x = x;
            st.y = y;
        }
        self.conn
            .configure_window(
                self.window,
                &x11rb::protocol::xproto::ConfigureWindowAux::new()
                    .x(x as i32)
                    .y(y as i32),
            )
            .map_err(|e| format!("{e}"))?;
        self.conn
            .map_window(self.window)
            .map_err(|e| format!("{e}"))?;
        self.conn.flush().map_err(|e| format!("{e}"))
    }

    /// 隐藏组件。
    pub fn hide(&self) -> Result<(), String> {
        self.conn
            .unmap_window(self.window)
            .map_err(|e| format!("{e}"))?;
        self.conn.flush().map_err(|e| format!("{e}"))
    }

    /// 非阻塞轮询点击事件。
    pub fn try_event(&self) -> Option<PillEvent> {
        self.evt_rx.try_recv().ok()
    }

    /// 更新状态并重绘上屏（调用方以 ~10-30fps 节流调用）。
    pub fn update(&self, phase: PillPhase, level: f32) -> Result<(), String> {
        {
            let mut st = self.state.lock().unwrap();
            st.phase = phase;
            st.level = level;
        }
        self.render_upload()
    }

    fn render_upload(&self) -> Result<(), String> {
        let st = self.state.lock().unwrap();
        let mut px = tiny_skia::Pixmap::new(PILL_W as u32, PILL_H as u32)
            .ok_or("failed to create pixmap")?;
        let now = self.render_clock.elapsed().as_secs_f32();
        let anim = 0.5 + 0.5 * (now * std::f32::consts::TAU * 1.2).sin();
        let cy = PILL_H as f32 / 2.0;
        let mut x = 12.0_f32;

        // 深色药丸背景：中间矩形 + 两端半圆（stadium）
        let r = RADIUS as f32;
        let w = PILL_W as f32;
        let h = PILL_H as f32;
        let mut fill = tiny_skia::Paint::default();
        fill.set_color_rgba8(26, 26, 30, 244);
        let body = tiny_skia::Rect::from_xywh(r, 0.0, w - 2.0 * r, h).ok_or("rect")?;
        px.fill_rect(body, &fill, tiny_skia::Transform::identity(), None);
        fill_circle(&mut px, r, h / 2.0, r, (26, 26, 30, 244));
        fill_circle(&mut px, w - r, h / 2.0, r, (26, 26, 30, 244));

        match st.phase {
            PillPhase::Hidden => {} // 隐藏态不渲染
            PillPhase::Recording => {
                // 脉冲红点
                let mut dot = tiny_skia::Paint::default();
                dot.set_color_rgba8(235, 70, 70, 255);
                fill_circle(
                    &mut px,
                    x + 5.0,
                    cy,
                    4.0 + 1.1 * anim,
                    (235, 70, 70, 255),
                );
                x += 15.0;
                // 电平条 ×5
                let level = st.level.clamp(0.02, 1.0);
                for i in 0..5 {
                    let h = 3.0_f32
                        + 12.0 * level
                            * (0.55
                                + 0.45 * (now * 6.0 + i as f32 * 1.1).sin().abs());
                    let rect = tiny_skia::Rect::from_xywh(
                        x + i as f32 * 6.0 - 1.0,
                        cy - h / 2.0,
                        2.0,
                        h,
                    )
                    .ok_or("rect")?;
                    let mut bar = tiny_skia::Paint::default();
                    bar.set_color_rgba8(120, 200, 255, 255);
                    px.fill_rect(rect, &bar, tiny_skia::Transform::identity(), None);
                }
                draw_x(&mut px, PILL_W as f32 - X_ZONE as f32 / 2.0, cy);
            }
            PillPhase::Optimizing => {
                // 旋转点环（无字体 spinner）
                let scx = PILL_H as f32;
                for i in 0..6 {
                    let ang = now * std::f32::consts::TAU + i as f32 * std::f32::consts::FRAC_PI_3;
                    fill_circle(
                        &mut px,
                        scx + 6.5 * ang.cos(),
                        cy + 6.5 * ang.sin(),
                        1.6 + 1.0 * (i as f32 / 6.0),
                        (120, 200, 255, 255),
                    );
                }
                draw_x(&mut px, PILL_W as f32 - X_ZONE as f32 / 2.0, cy);
            }
        }

        // RGBA → BGRA
        let mut bgra = Vec::with_capacity((PILL_W as usize) * (PILL_H as usize) * 4);
        for ppx in px.pixels() {
            let c = ppx.demultiply();
            bgra.extend_from_slice(&[c.blue(), c.green(), c.red(), c.alpha()]);
        }
        self.conn
            .put_image(
                x11rb::protocol::xproto::ImageFormat::Z_PIXMAP,
                self.window,
                self.gc,
                PILL_W as u16,
                PILL_H as u16,
                0,
                0,
                0,
                self.depth,
                bgra.as_slice(),
            )
            .map_err(|e| format!("put_image failed: {e}"))?;
        self.conn.flush().map_err(|e| format!("{e}"))
    }
}
