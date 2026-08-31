#!/usr/bin/env bash
# 单轮 E2E：monitor 源回放测试音频 + xdotool 热键驱动 live 模式。
# 输出一行指标：round,seg_count,draft_ms_avg,final_ms,final_text,cerr
# 依赖：xdotool paplay pactl；应用由本脚本启动并在结束时停止。
set -u
REPO="$(cd "$(dirname "$0")/../.." && pwd)"
WAV="${WAV:-$REPO/../../models/linux-voice-input/sensevoice-small/2024-07-17/zh.wav}"
WAV="$HOME/models/linux-voice-input/sensevoice-small/2024-07-17/zh.wav"
ROUND="${1:-0}"
ENGINE="${ENGINE:-qwen3}"
LOG=/tmp/lvi-night-$ROUND.log
REF="开放时间早上9点至下午5点"   # zh.wav 参考文本（去标点）

cd "$REPO"
./target/release/lvi live --no-inject --no-gui --engine "$ENGINE" > "$LOG" 2>&1 &
APP=$!
sleep 5

MON="$(pactl get-default-sink).monitor"
OLD_SRC="$(pactl get-default-source)"
pactl set-default-source "$MON"
OLD_VOL="$(pactl get-sink-volume @DEFAULT_SINK@ | grep -o '[0-9]*%' | head -1)"
pactl set-sink-volume @DEFAULT_SINK@ 35%   # 夜间测试音量

xdotool key --clearmodifiers ctrl+alt+space
sleep 0.5
paplay "$WAV"
sleep 1
xdotool key --clearmodifiers ctrl+alt+space
sleep 7   # 终稿 + 迟到草稿

pkill -x lvi; wait $APP 2>/dev/null
pactl set-default-source "$OLD_SRC"
[ -n "${OLD_VOL:-}" ] && pactl set-sink-volume @DEFAULT_SINK@ "$OLD_VOL"

# ---- 指标提取 ----
DRAFT_MS=$(grep -o '草稿+ .*（[0-9.]*ms）' "$LOG" | grep -o '[0-9.]*ms' | tr -d 'ms' | awk '{s+=$1;n++} END {if(n>0) printf "%.0f", s/n; else print "NA"}')
SEGS=$(grep -c '草稿+' "$LOG" 2>/dev/null || echo 0)
FINAL_MS=$(grep -o '终稿（[0-9.]*ms）' "$LOG" | grep -o '[0-9.]*ms' | tr -d 'ms' | head -1)
FINAL_MS=${FINAL_MS:-NA}
FINAL_TEXT=$(grep '^终稿' "$LOG" | sed 's/^终稿（[0-9.]*ms）：//' | head -1)
PANIC=$(grep -c 'panicked' "$LOG" 2>/dev/null || echo 0)

# CER 代理：终稿 vs 参考文本的归一化编辑距离
CERR="NA"
if [ -n "${FINAL_TEXT:-}" ] && [ "$FINAL_TEXT" != "${FINAL_TEXT#终稿}" ]; then :; fi
python3 - "$FINAL_TEXT" "$REF" <<'PY' > /tmp/lvi-cerr 2>/dev/null
import sys
final, ref = sys.argv[1], sys.argv[2]
import re
strip = lambda s: re.sub(r'[，。：；？！、\s]', '', s)
a, b = strip(final), strip(ref)
if not b: print("NA"); raise SystemExit
dp = list(range(len(b)+1))
for i,ca in enumerate(a,1):
    prev = dp[0]; dp[0] = i
    for j,cb in enumerate(b,1):
        cur = min(dp[j]+1, dp[j-1]+1, prev + (ca!=cb))
        prev = dp[j]; dp[j] = cur
print(f"{dp[-1]/len(b):.3f}")
PY
CERR=$(cat /tmp/lvi-cerr 2>/dev/null || echo NA)
echo "$ROUND,$SEGS,${DRAFT_MS}ms,${FINAL_MS}ms,$PANIC,$CERR,${FINAL_TEXT:0:60}"
