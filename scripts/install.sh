#!/usr/bin/env bash
# LinuxVoiceInput 安装器：构建 + 安装二进制 + IBus 引擎 + systemd 用户服务
# 用户级安装，全程免 root。重复执行幂等（升级 = 重跑）。
set -e
REPO="$(cd "$(dirname "$0")/.." && pwd)"
BIN_DIR="$HOME/.local/bin"
IBUS_DIR="$HOME/.local/share/ibus"
CONF_DIR="$HOME/.config/linux-voice-input"
SYSTEMD_DIR="$HOME/.config/systemd/user"

# ---- 1. 构建 ----
cd "$REPO"
echo "==> cargo build --release --features mic"
cargo build --release --features mic
# 服务在跑则先停：运行中的二进制文件无法被覆盖（Text file busy）
systemctl --user stop lvi.service 2>/dev/null || true
mkdir -p "$BIN_DIR"
cp target/release/lvi "$BIN_DIR/lvi"

# ---- 2. IBus 引擎组件（用户级）----
mkdir -p "$IBUS_DIR/component" "$IBUS_DIR/lvi"
cp engines/ibus/lvi.xml "$IBUS_DIR/component/lvi.xml"
cp engines/ibus/lvi-ibus-engine.py "$IBUS_DIR/lvi/lvi-ibus-engine.py"
chmod +x "$IBUS_DIR/lvi/lvi-ibus-engine.py"
# 组件 exec 指向安装后的稳定位置
sed -i "s|$REPO/engines/ibus/lvi-ibus-engine.py|$IBUS_DIR/lvi/lvi-ibus-engine.py|" "$IBUS_DIR/component/lvi.xml"
ibus write-cache --system 2>/dev/null || true

# ---- 3. systemd 用户服务（随图形会话自启，崩溃自拉起）----
mkdir -p "$SYSTEMD_DIR" "$CONF_DIR"
# 捕获当前图形会话环境：用户服务默认不继承 DISPLAY/XAUTHORITY
ENV_FILE="$CONF_DIR/session.env"
: > "$ENV_FILE"
[ -n "${DISPLAY:-}" ] && echo "DISPLAY=$DISPLAY" >> "$ENV_FILE"
[ -n "${XAUTHORITY:-}" ] && echo "XAUTHORITY=$XAUTHORITY" >> "$ENV_FILE"
cat > "$SYSTEMD_DIR/lvi.service" <<UNIT
[Unit]
Description=LinuxVoiceInput voice input service
PartOf=graphical-session.target

[Service]
EnvironmentFile=$ENV_FILE
ExecStart=$BIN_DIR/lvi serve
Restart=on-failure
RestartSec=2

[Install]
WantedBy=graphical-session.target
UNIT
systemctl --user daemon-reload
systemctl --user enable lvi.service >/dev/null 2>&1 || true
systemctl --user start lvi.service

echo
VERSION="$(git -C "$REPO" log -1 --format=%h 2>/dev/null || echo unknown)"
echo
echo "installed:"
echo "  binary:   $BIN_DIR/lvi     (subcommand: serve, git $VERSION)"
echo "  ibus:     $IBUS_DIR/lvi/    (engine component registered)"
echo "  service:  lvi.service       (enabled: autostarts at login, restarts on crash)"
echo "next steps:"
echo "  1. GNOME Settings > Keyboard > Input Sources: add 'Voice Input (lvi)'"
echo "  2. ibus was already running? run: ibus restart"
echo "  3. logs: journalctl --user -u lvi -f"
