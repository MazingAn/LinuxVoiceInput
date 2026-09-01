#!/usr/bin/env bash
# 日志含听写明文：仅属主可读
umask 077
# 语音输入法启动脚本
# 如果已有实例在跑，先停掉
pkill -x lvi 2>/dev/null
sleep 0.5
cd "$(dirname "$0")"
nohup ./target/release/lvi daemon --engine qwen3 > /tmp/lvi-daemon.log 2>&1 &
echo "已启动，日志: /tmp/lvi-daemon.log"
echo "按 Ctrl+Alt+Space 切到语音输入，直接说话"
