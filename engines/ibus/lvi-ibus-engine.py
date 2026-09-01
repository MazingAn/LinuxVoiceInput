#!/usr/bin/env python3
"""LinuxVoiceInput 的 IBus 引擎薄壳（Roadmap M1，ADR-013）。

职责仅为三件事的翻译层：
- 引擎激活 → 连接 lvi daemon 控制接口（UDS/JSON）
- daemon Partial 事件 → update_preedit_text（光标处内联流式草稿）
- daemon Final 事件 → commit_text（框架保证光标落点）

不做识别、不做状态管理。日志：/tmp/lvi-ibus-engine.log
"""
import gi
import json
import logging
import os
import re
import socket
import threading

gi.require_version("IBus", "1.0")
from gi.repository import IBus, GLib  # noqa: E402

LOG_PATH = "/tmp/lvi-ibus-engine.log"
SOCK = os.path.join(os.environ.get("XDG_RUNTIME_DIR", "/tmp"), "lvi-input.sock")

logging.basicConfig(filename=LOG_PATH, level=logging.DEBUG,
                    format="%(asctime)s %(levelname)s %(message)s")
log = logging.getLogger("lvi")


class LVIClient:
    """daemon UDS 客户端：事件→GLib 主循环派发。"""

    def __init__(self, dispatch):
        self.dispatch = dispatch
        self.sock = None

    def connect_daemon(self):
        try:
            self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            self.sock.connect(SOCK)
            log.info("daemon 已连接: %s", SOCK)
            threading.Thread(target=self._read_loop, daemon=True).start()
            return True
        except Exception as e:  # noqa: BLE001
            log.warning("daemon 连接失败: %s", e)
            self.sock = None
            return False

    def _read_loop(self):
        buf = b""
        while True:
            try:
                data = self.sock.recv(4096)
                if not data:
                    log.warning("daemon 断开")
                    self.sock = None  # 复位后 send/do_enable 可重连
                    return
                buf += data
                while b"\n" in buf:
                    line, buf = buf.split(b"\n", 1)
                    if line.strip():
                        try:
                            ev = json.loads(line)
                        except json.JSONDecodeError:
                            log.warning("坏事件行: %r", line)
                            continue
                        GLib.idle_add(self.dispatch, ev)
            except Exception as e:  # noqa: BLE001
                log.exception("读事件异常: %s", e)
                self.sock = None
                return

    def send(self, cmd):
        """发命令给 daemon；连接缺失/失效时自动重连一次。"""
        if self.sock is None:
            log.info("连接缺失，重连 daemon…")
            if not self.connect_daemon():
                return False
        try:
            self.sock.sendall((cmd + "\n").encode())
            log.debug("→ %s", cmd)
            return True
        except Exception as e:  # noqa: BLE001
            log.warning("发送 %s 失败: %s，重连重试", cmd, e)
            self.sock = None
            if self.connect_daemon():
                try:
                    self.sock.sendall((cmd + "\n").encode())
                    return True
                except Exception:  # noqa: BLE001
                    log.exception("重试发送仍失败")
        return False


class Engine(IBus.Engine):
    """语音输入引擎：enabled 期间持续会话。"""

    def __init__(self, bus, obj_path, engine_name):
        self.session_active = False
        if hasattr(IBus.Engine.props, "has_focus_id"):
            super().__init__(connection=bus.get_connection(),
                             object_path=obj_path,
                             has_focus_id=True)
            log.info("ibus 支持焦点 id")
        else:
            super().__init__(connection=bus.get_connection(),
                             object_path=obj_path)
        self.engine_name = engine_name
        self.client = LVIClient(self._dispatch)
        self.client.connect_daemon()

    def _dispatch(self, ev):
        t = ev.get("type")
        text = ev.get("text", "")
        if t == "partial":
            self.preedit = text
            self.update_preedit_text(IBus.Text.new_from_string(text),
                                     len(text), True)
            self.session_active = True
        elif t == "final":
            if text:  # 空终稿（无语音/全噪声）不上屏，仅清 preedit
                self.commit_text(IBus.Text.new_from_string(text))
            self.preedit = ""
            self.session_active = False
            self.update_preedit_text(IBus.Text.new_from_string(""), 0, False)
            log.info("已 commit: %s", text)
        elif t == "state":
            log.info("daemon state: %s", text)
            if text == "recording":
                self.session_active = True
        elif t == "cancelled":
            self.preedit = ""
            self.session_active = False
            self.update_preedit_text(IBus.Text.new_from_string(""), 0, False)
        return False

    def do_process_key_event(self, keyval, keycode, state):
        # 输入法标准交互（ADR-012 语义，IBus 原生按键拦截）：
        # 录音会话中：回车=提交润色，Esc=取消；其余按键原样放行。
        if self.session_active:
            if keyval in (0xFF0D, 0xFF8D):  # Return / KP_Enter
                log.info("拦截回车 → 提交润色")
                self.client.send("finalize")
                return True
            if keyval == 0xFF1B:  # Escape
                log.info("拦截 Esc → 取消")
                self.client.send("cancel")
                self.session_active = False
                self.update_preedit_text(IBus.Text.new_from_string(""), 0, False)
                return True
        return False

    def do_enable(self):
        log.info("引擎启用 → 请求开始会话")
        self.session_active = True
        if not self.client.sock:
            self.client.connect_daemon()
        self.client.send("start")

    def do_disable(self):
        log.info("引擎停用 → 请求结束会话")
        self.session_active = False
        self.client.send("stop")
        self.update_preedit_text(IBus.Text.new_from_string(""), 0, False)

    def do_focus_in(self):
        log.debug("focus in")

    def do_focus_out(self):
        log.debug("focus out")


class Factory(IBus.Factory):
    def __init__(self, bus):
        super().__init__(connection=bus.get_connection(),
                         object_path=IBus.PATH_FACTORY)
        self.bus = bus
        self.count = 0

    def do_create_engine(self, engine_name):
        self.count += 1
        obj_path = f"/org/lvi/Input/Engine/{self.count}"
        log.info("创建引擎 %s @ %s", engine_name, obj_path)
        return Engine(self.bus, obj_path, engine_name)


class IMApp:
    def __init__(self, exec_by_ibus: bool):
        self.mainloop = GLib.MainLoop()
        self.bus = IBus.Bus()
        if not self.bus.is_connected():
            log.error("无法连接 ibus-daemon")
            raise SystemExit(1)
        self.bus.connect("disconnected", lambda _b: self.mainloop.quit())
        self.factory = Factory(self.bus)
        if exec_by_ibus:
            self.bus.request_name("org.lvi.IBus", 0)

    def run(self):
        self.mainloop.run()


if __name__ == "__main__":
    log.info("lvi ibus engine 启动")
    IMApp(exec_by_ibus=True).run()
