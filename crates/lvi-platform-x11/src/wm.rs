//! X11 窗口管理辅助：非激活面板（对标 macOS NSNonactivatingPanel）。
//!
//! 悬浮窗按钮被点击时默认会夺走焦点——粘贴就打不进用户的目标应用了。
//! X11 的做法：把窗口 WM_HINTS 的 input 位设为 False，WM 不再因点击
//! 聚焦它；鼠标事件仍正常送达，焦点始终留在用户目标应用。

use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;

/// 按标题查找窗口并把 input hint 设为 False。窗口可能尚未映射，
/// 返回 false 表示未找到（调用方可稍后重试）。
pub fn set_non_activating(title: &str) -> bool {
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return false;
    };
    let root = match conn.setup().roots.get(screen_num) {
        Some(r) => r.root,
        None => return false,
    };
    let Ok(tree) = conn.query_tree(root).unwrap().reply() else {
        return false;
    };
    let (wm_name, wm_hints) = match (
        conn.intern_atom(false, b"WM_NAME").unwrap().reply(),
        conn.intern_atom(false, b"WM_HINTS").unwrap().reply(),
    ) {
        (Ok(n), Ok(h)) => (n.atom, h.atom),
        _ => return false,
    };
    for win in tree.children {
        let Ok(name) = conn.get_property(false, win, wm_name, AtomEnum::STRING, 0, 256)
            .unwrap()
            .reply()
        else {
            continue;
        };
        if String::from_utf8_lossy(&name.value).trim() == title {
            // WM_HINTS（format 32，9 字）：flags, input, initial_state, icon...
            // flags bit1(=2) 表示 input 字段有效；input=0 表示不参与焦点。
            let hints: [u32; 9] = [2, 0, 0, 0, 0, 0, 0, 0, 0];
            let mut bytes = Vec::with_capacity(36);
            for h in hints {
                bytes.extend_from_slice(&h.to_ne_bytes());
            }
            let _ = conn.change_property(
                PropMode::REPLACE,
                win,
                wm_hints,
                wm_hints,
                32,
                9,
                &bytes,
            );
            let _ = conn.flush();
            return true;
        }
    }
    false
}
