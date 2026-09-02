#!/usr/bin/env python3
"""LinuxVoiceInput 的 IBus 引擎薄壳。

定位：daemon 与 IBus 框架之间的翻译层。
功能：引擎激活 → 连接 daemon 控制接口（UDS/JSON）并发送 start；
daemon Partial 事件 → update_preedit_text（光标处内联流式草稿）；
daemon Final 事件 → commit_text（框架保证光标落点）。
设计原则：不做识别、不做状态管理；换输入法框架 = 按同一 socket 协议
另写平级薄壳，daemon 侧零改动。日志：/tmp/lvi-ibus-engine.log
"""
import gi
import json
import logging
import os
import socket
import threading

gi.require_version("IBus", "1.0")
from gi.repository import IBus, GLib  # noqa: E402

# 日志/事件含听写明文：收紧到仅属主可读
os.umask(0o077)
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
        # 读线程与 GLib 主线程（send/重连）都会替换/使用 sock
        self.lock = threading.Lock()

    def connect_daemon(self):
        with self.lock:
            self._close_locked()
            try:
                self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                self.sock.connect(SOCK)
            except Exception as e:  # noqa: BLE001
                log.warning("failed to connect daemon: %s", e)
                self.sock = None
                return False
        log.info("daemon connected: %s", SOCK)
        threading.Thread(target=self._read_loop, daemon=True).start()
        return True

    def _close_locked(self):
        if self.sock is not None:
            try:
                self.sock.close()
            except OSError:
                pass
            self.sock = None

    def close(self):
        with self.lock:
            self._close_locked()

    def _read_loop(self):
        buf = b""
        while True:
            with self.lock:
                sock = self.sock
            if sock is None:
                return
            try:
                data = sock.recv(4096)
                if not data:
                    log.warning("daemon disconnected")
                    self.close()  # 复位后 send/do_enable 可重连
                    return
                buf += data
                while b"\n" in buf:
                    line, buf = buf.split(b"\n", 1)
                    if line.strip():
                        try:
                            ev = json.loads(line)
                        except json.JSONDecodeError:
                            log.warning("bad event line: %r", line)
                            continue
                        GLib.idle_add(self.dispatch, ev)
            except Exception as e:  # noqa: BLE001
                log.exception("read loop error: %s", e)
                self.close()
                return

    def send(self, cmd):
        """发命令给 daemon；连接缺失/失效时自动重连一次。"""
        for attempt in (1, 2):
            with self.lock:
                sock = self.sock
            if sock is None:
                if attempt == 2 or not self.connect_daemon():
                    return False
                with self.lock:
                    sock = self.sock
            try:
                sock.sendall((cmd + "\n").encode())
                log.debug("→ %s", cmd)
                return True
            except Exception as e:  # noqa: BLE001
                log.warning("send %s failed: %s, reconnecting", cmd, e)
                self.close()
        return False


class Engine(IBus.Engine):
    """语音输入引擎：enabled 期间持续会话。"""

    def __init__(self, bus, obj_path, engine_name):
        self.session_active = False
        self.zombie = False  # 被 Factory 新实例接替后不再消费事件/发命令
        self.preedit = ""
        if hasattr(IBus.Engine.props, "has_focus_id"):
            super().__init__(connection=bus.get_connection(),
                             object_path=obj_path,
                             has_focus_id=True)
            log.info("ibus supports focus id")
        else:
            super().__init__(connection=bus.get_connection(),
                             object_path=obj_path)
        self.engine_name = engine_name
        self.client = LVIClient(self._dispatch)
        self.client.connect_daemon()
        GLib.timeout_add_seconds(10, self.heartbeat)

    def retire(self):
        """让位于新 Engine 实例：断开 daemon 连接，停止消费事件。
        否则多实例并存会把同一条 final 各 commit 一遍（重复上屏）。"""
        self.zombie = True
        self.session_active = False
        self.client.close()
        log.info("instance retired (superseded)")

    def _dispatch(self, ev):
        if self.zombie:
            return False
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
            log.info("committed: %s", text)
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
        # 只处理按下，release 直接放行（否则回车一次触发两条 finalize）
        if state & IBus.ModifierType.RELEASE_MASK:
            return False
        # 输入法标准交互（IBus 原生按键拦截）：
        # 录音会话中：回车=提交润色，Esc=取消；其余按键原样放行。
        if self.session_active:
            if keyval in (0xFF0D, 0xFF8D):  # Return / KP_Enter
                log.info("Enter intercepted -> finalize")
                if self.client.send("finalize"):
                    return True
                # daemon 不可达：不吞键，放行回车并复位会话态
                log.warning("finalize send failed, passing Enter through")
                self.session_active = False
                return False
            if keyval == 0xFF1B:  # Escape
                log.info("Esc intercepted -> cancel")
                if self.client.send("cancel"):
                    self.session_active = False
                    self.update_preedit_text(IBus.Text.new_from_string(""), 0, False)
                    return True
                log.warning("cancel send failed, passing Esc through")
                self.session_active = False
                return False
        return False

    def do_enable(self):
        log.info("engine enabled -> starting session")
        self.session_active = True
        if not self.client.sock:
            self.client.connect_daemon()
        self.client.send("engine-on")
        self.client.send("start")

    def do_disable(self):
        log.info("engine disabled -> stopping session")
        self.session_active = False
        self.client.send("stop")
        self.client.send("engine-off")
        self.update_preedit_text(IBus.Text.new_from_string(""), 0, False)

    def heartbeat(self):
        """daemon 重启等意外断连的自愈：重连后按引擎状态恢复会话。"""
        if self.zombie:
            return False  # 停止心跳
        if self.client.sock is None and self.client.connect_daemon():
            if self.session_active:
                self.client.send("engine-on")
                self.client.send("start")
        return True  # 继续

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
        self.current = None  # 仅最新实例消费事件，旧实例退役

    def do_create_engine(self, engine_name):
        self.count += 1
        obj_path = f"/org/lvi/Input/Engine/{self.count}"
        log.info("create engine %s @ %s", engine_name, obj_path)
        engine = Engine(self.bus, obj_path, engine_name)
        if self.current is not None and self.current is not engine:
            self.current.retire()
        self.current = engine
        return engine


class IMApp:
    def __init__(self, exec_by_ibus: bool):
        self.mainloop = GLib.MainLoop()
        self.bus = IBus.Bus()
        if not self.bus.is_connected():
            log.error("failed to connect to ibus-daemon")
            raise SystemExit(1)
        self.bus.connect("disconnected", lambda _b: self.mainloop.quit())
        self.factory = Factory(self.bus)
        if exec_by_ibus:
            # flags=1 (REPLACE_EXISTING)：ibus 重启拉起新实例时接管总线名；
            # 此处不使用 IBus.BusNameFlags（部分 gir 版本无此枚举）
            self.bus.request_name("org.lvi.IBus", 1)

    def run(self):
        self.mainloop.run()


if __name__ == "__main__":
    log.info("lvi ibus engine started")
    IMApp(exec_by_ibus=True).run()
