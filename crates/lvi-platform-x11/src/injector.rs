//! 定位：文本注入的 X11 实现（overlay 过渡路径专用）。
//!
//! 功能：剪贴板写入 + Ctrl+V 粘贴草稿/终稿；XTest BackSpace 退格清稿；
//! diff 为零时跳过，避免无谓的清稿闪屏。
//!
//! 设计原则：只依赖 x11rb 与三个按键（Ctrl/V/BackSpace），不引入
//! enigo/xdotool——keymap 初始化在部分会话会失败/阻塞；非线程安全，
//! 统一在注入线程执行。

use std::io::Write;
use std::process::{Command, Stdio};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::ConnectionExt as _;
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::xproto::Keycode;

// Keysyms：Control_L / v / BackSpace
const KS_CONTROL_L: u32 = 0xffe3;
const KS_V: u32 = 0x0076;
const KS_BACKSPACE: u32 = 0xff08;
const KEY_PRESS: u8 = 2;
const KEY_RELEASE: u8 = 3;

pub struct TextInjectorX11 {
    conn: x11rb::rust_connection::RustConnection,
    root: x11rb::protocol::xproto::Window,
    kc_ctrl: Keycode,
    kc_v: Keycode,
    kc_backspace: Keycode,
}

impl TextInjectorX11 {
    pub fn new() -> Result<Self, String> {
        let (conn, screen_num) =
            x11rb::connect(None).map_err(|e| format!("X11 connect failed: {e}"))?;
        let root = conn
            .setup()
            .roots
            .get(screen_num)
            .ok_or("no available screen")?
            .root;

        // XTest 扩展可用性检查
        let xt = conn
            .xtest_get_version(2, 2)
            .map_err(|e| format!("XTest query failed: {e}"))?
            .reply()
            .map_err(|e| format!("XTest reply failed: {e}"))?;
        if xt.major_version < 2 {
            return Err("XTest extension unavailable".into());
        }

        let (kc_ctrl, kc_v, kc_backspace) = Self::find_keycodes(&conn)?;
        Ok(Self { conn, root, kc_ctrl, kc_v, kc_backspace })
    }

    /// 在当前键盘映射中查找目标 keysym 对应的 keycode。
    fn find_keycodes(
        conn: &x11rb::rust_connection::RustConnection,
    ) -> Result<(Keycode, Keycode, Keycode), String> {
        let setup = conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let count = max - min + 1;
        let reply = conn
            .get_keyboard_mapping(min, count)
            .map_err(|e| format!("{e}"))?
            .reply()
            .map_err(|e| format!("{e}"))?;
        let per = reply.keysyms_per_keycode as usize;
        let want = [(KS_CONTROL_L, "Control_L"), (KS_V, "v"), (KS_BACKSPACE, "BackSpace")];
        let mut found = [None::<Keycode>; 3];
        for (idx, keysyms) in reply.keysyms.chunks(per).enumerate() {
            for (i, (ks, _name)) in want.iter().enumerate() {
                if found[i].is_none() && keysyms.contains(ks) {
                    found[i] = Some(min + idx as Keycode);
                }
            }
        }
        for (i, (_ks, name)) in want.iter().enumerate() {
            found[i].ok_or_else(|| format!("keysym {name} not found in keymap (unusual layout?)"))?;
        }
        Ok((found[0].unwrap(), found[1].unwrap(), found[2].unwrap()))
    }

    fn fake_key(&self, event: u8, kc: Keycode) -> Result<(), String> {
        self.conn
            .xtest_fake_input(event, kc, 0, self.root, 0, 0, 0)
            .map_err(|e| format!("{e}"))?
            .check()
            .map_err(|e| format!("XTest send failed ({event}): {e}"))
    }

    fn key_click(&self, kc: Keycode) -> Result<(), String> {
        self.fake_key(KEY_PRESS, kc)?;
        self.fake_key(KEY_RELEASE, kc)?;
        self.conn.flush().map_err(|e| format!("{e}"))
    }

    fn ctrl_v(&self) -> Result<(), String> {
        self.fake_key(KEY_PRESS, self.kc_ctrl)?;
        let r = self.key_click(self.kc_v);
        self.fake_key(KEY_RELEASE, self.kc_ctrl)?;
        self.conn.flush().map_err(|e| format!("{e}"))?;
        r
    }

    fn set_clipboard(text: &str) -> Result<(), String> {
        let mut child = Command::new("xclip")
            .args(["-selection", "clipboard", "-in"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to spawn xclip (is xclip installed?): {e}"))?;
        child
            .stdin
            .take()
            .ok_or("xclip stdin unavailable")?
            .write_all(text.as_bytes())
            .map_err(|e| format!("failed to write clipboard: {e}"))?;
        let status = child.wait().map_err(|e| format!("{e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err("xclip exited abnormally".into())
        }
    }

    /// 流式草稿增量：写剪贴板 + 粘贴（不经输入法组合态）。
    pub fn append_draft(&mut self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        Self::set_clipboard(text)?;
        self.ctrl_v()
    }

    /// 用最终文本替换当前草稿；diff 为零时跳过，避免无谓的清稿闪屏。
    pub fn replace_draft(&mut self, draft: &str, final_text: &str) -> Result<(), String> {
        if draft == final_text {
            return Ok(());
        }
        for _ in 0..draft.chars().count() {
            self.key_click(self.kc_backspace)?;
        }
        self.append_draft(final_text)
    }

    /// 取消：清除已上屏草稿。
    pub fn clear_draft(&mut self, draft: &str) -> Result<(), String> {
        self.replace_draft(draft, "")
    }
}
