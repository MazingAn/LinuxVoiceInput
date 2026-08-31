//! X11 全局光标位置查询（悬浮窗跟随光标用）。

use x11rb::connection::Connection;
use x11rb::protocol::xproto::ConnectionExt;

/// 返回全局屏幕坐标 (x, y)；X11 不可用时 None。
pub fn cursor_pos() -> Option<(i32, i32)> {
    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen_num)?.root;
    let reply = conn.query_pointer(root).ok()?.reply().ok()?;
    Some((i32::from(reply.root_x), i32::from(reply.root_y)))
}
