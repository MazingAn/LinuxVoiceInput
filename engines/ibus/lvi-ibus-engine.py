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
import socket
import threading

gi.require_version("IBus", "1.0")
from gi.repository import IBus, GLib, Gio  # noqa: E402

LOG_PATH = "/tmp/lvi-ibus-engine.log"
SOCK = os.path.join(os.environ.get("XDG_RUNTIME_DIR", "/tmp"), "lvi-input.sock")

logging.basicConfig(filename=LOG_PATH, level=logging.DEBUG,
                    format="%(asctime)s %(levelname)s %(message)s")
log = logging.getLogger("lvi")


class LVIClient:
    """daemon UDS 客户端：事件→回调（GLib 主循环派发），命令→daemon。"""

    def __init__(self, on_partial, on_final, on_state):
        self.on_partial = on_partial
        self.on_final = on_final
        self.on_state = on_state
        self.sock = None
        self.wlock = threading.Lock()

    def connect(self):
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
                    log.warning("daemon 连接断开，3 秒后重连")
                    self.sock = None
                    import time
                    time.sleep(3)
                    self.connect()
                    return
                buf += data
                while b"\n" in buf:
                    line, buf = buf.split(b"\n", 1)
                    if not line.strip():
                        continue
                    ev = json.loads(line)
                    GLib.idle_add(self._dispatch, ev)
            except Exception as e:  # noqa: BLE001
                log.exception("读事件异常: %s", e)
                return

    def _dispatch(self, ev):
        t, text = ev.get("type"), ev.get("text", "")
        if t == "partial":
            self.on_partial(text)
        elif t == "final":
            self.on_final(text)
        elif t == "state":
            self.on_state(text)
        return False

    def send(self, cmd: str):
        if self.sock:
            with self.wlock:
                try:
                    self.sock.sendall(json.dumps({"cmd": cmd}).encode())
                except Exception as e:  # noqa: BLE001
                    log.warning("发送命令失败: %s", e)


class Engine(IBus.EngineBase):
    """语音输入引擎：enabled 期间持续会话。"""

    def __init__(self, *args):
        super().__init__(*args)
        self.client = LVIClient(self._on_partial, self._on_final, self._on_state)
        self.enabled = False
        self.preedit = ""

    def _on_partial(self, text):
        self.preedit = text
        self.update_preedit_text(IBus.Text.new_from_string(text),
                                 len(text), True)

    def _on_final(self, text):
        self.commit_text(IBus.Text.new_from_string(text))
        self.preedit = ""
        self.update_preedit_text(IBus.Text.new_from_string(""), 0, False)

    def _on_state(self, state):
        log.info("daemon state: %s", state)

    # ---- IBus 生命周期 ----
    def do_enable(self):
        self.enabled = True
        log.info("引擎启用")
        if not self.client.connect():
            # daemon 未起：稍后重试由用户重新切换输入源触发
            log.error("lvi daemon 未运行（lvi daemon）")
        self.client.send("start")

    def do_disable(self):
        self.enabled = False
        log.info("引擎停用")
        self.client.send("stop")
        self.update_preedit_text(IBus.Text.new_from_string(""), 0, False)

    def do_focus_in(self):
        log.debug("focus in")

    def do_focus_out(self):
        log.debug("focus out")
        # 焦点切走不结束会话：回来继续输入（daemon 侧静默自动出终稿）


class IMApp:
    """IBus 组件入口：实现 org.freedesktop.IBus.EngineFactory。"""

    def __init__(self):
        self.mainloop = GLib.MainLoop()
        self.bus = IBus.Bus()
        if not self.bus.is_connected():
            log.error("无法连接 ibus-daemon")
            raise SystemExit(1)
        self.factory = IBus.Factory.new(self.bus.get_connection())
        self.factory.connect("create-engine", self._create_engine)
        self.bus.request_name("org.freedesktop.IBus.lvi")

    def _create_engine(self, factory, engine_name):
        log.info("创建引擎: %s", engine_name)
        return Engine(engine_name)

    def run(self):
        self.mainloop.run()


if __name__ == "__main__":
    log.info("lvi ibus engine 启动")
    IMApp().run()
