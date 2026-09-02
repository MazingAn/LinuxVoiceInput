#!/usr/bin/env bash
# 日志含听写明文：仅属主可读
umask 077
# 语音输入法启动脚本
# daemon 自动避开 .monitor 回环源；如需固定某支麦克风：
# export LVI_PULSE_SOURCE=你的输入源名（pactl list short sources 查询）
# 如果已有实例在跑，先停掉
pkill -x lvi 2>/dev/null
sleep 0.5
cd "$(dirname "$0")"
# systemd 服务若已安装，先停掉避免双实例抢占 socket
systemctl --user stop lvi.service 2>/dev/null || true
nohup ./target/release/lvi serve --engine qwen3 > /tmp/lvi-daemon.log 2>&1 &
echo "started, log: /tmp/lvi-daemon.log"
echo "Ctrl+Alt+Space toggles voice input — just speak"
