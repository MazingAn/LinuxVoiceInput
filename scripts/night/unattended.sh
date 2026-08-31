#!/usr/bin/env bash
# 无人值守夜间循环：持续 E2E 扫描 + 回归检测 + 日志自动提交（不带 AI 修复）。
# 运行到次日 07:00 自动停止。日志：logs/night/
set -u
REPO="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$REPO"
echo "[$(date '+%F %T')] unattended loop started" >> logs/night/FINDINGS.md

while true; do
  H=$(date +%H)
  [ "$H" = "07" ] && { echo "[$(date '+%F %T')] 07:00 到达，夜间循环结束" >> logs/night/FINDINGS.md; break; }

  STAMP=$(date +%m%d-%H%M)
  echo "[$(date '+%F %T')] cycle $STAMP" >> logs/night/FINDINGS.md

  # 构建+单测失败 → 记录并跳过本轮 E2E（等下一个周期再试，可能是环境抖动）
  if ! cargo build --release --features mic 2>&1 | grep -E "^error"; then
    cargo test --workspace --release 2>&1 | grep "test result" >> "logs/night/unit-$STAMP.txt"
    bash scripts/night/sweep.sh > "logs/night/cycle-$STAMP.txt" 2>&1
    REG=$(grep -h ",1," logs/night/sweep-*.csv 2>/dev/null | wc -l)
    EMPTY_FINAL=$(awk -F, '$6=="1.000"' logs/night/sweep-*.csv 2>/dev/null | wc -l)
    echo "[$(date '+%F %T')] panics=$REG empty_final=$EMPTY_FINAL" >> logs/night/FINDINGS.md
    git add logs/night/ 2>/dev/null
    git commit -q -m "chore(night): sweep 数据 $STAMP" 2>/dev/null
  else
    echo "[$(date '+%F %T')] BUILD_FAILED，本轮跳过 E2E" >> logs/night/FINDINGS.md
  fi
  sleep 600   # 每 10 分钟一个周期
done
