#!/usr/bin/env bash
# 日志含听写明文：仅属主可读
umask 077
# 语音输入法启动脚本
# 锁定 USB 麦克风为采集源：系统默认输入可能被桌面/其它程序切到 .monitor
# （系统输出回环），重插 USB 后名字后缀也会变——每次启动动态解析
export LVI_PULSE_SOURCE="${LVI_PULSE_SOURCE:-$(pactl list short sources 2>/dev/null | awk '$2 ~ /usb-K66/ && $2 !~ /monitor/ {print $2; exit}')}"
# 如果已有实例在跑，先停掉
pkill -x lvi 2>/dev/null
sleep 0.5
cd "$(dirname "$0")"
nohup ./target/release/lvi daemon --engine qwen3 > /tmp/lvi-daemon.log 2>&1 &
echo "已启动，日志: /tmp/lvi-daemon.log"
echo "按 Ctrl+Alt+Space 切到语音输入，直接说话"
