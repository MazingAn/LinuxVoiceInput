#!/usr/bin/env bash
# 参数扫描 + 稳定性循环：多轮 E2E，产出 CSV 与最优参数建议。
# 用法：scripts/night/sweep.sh [轮数/参数组数]
set -u
REPO="$(cd "$(dirname "$0")/../.." && pwd)"
STAMP=$(date +%m%d-%H%M)
CSV="logs/night/sweep-$STAMP.csv"
mkdir -p logs/night
echo "round,segs,draft_ms,final_ms,panic,cerr,final_text" > "$CSV"

cd "$REPO"
cargo build --release --features mic 2>&1 | grep -E "^error" && { echo "BUILD_FAILED" >> "$CSV"; exit 1; }
cargo test --workspace --release 2>&1 | grep "test result" | awk -v ts="$STAMP" '{s+=$4} END {print ts",unit_tests_passed,"s >> "logs/night/unit.csv"}'

i=0
# 参数矩阵：强制切段 × VAD 静音阈值
for FS in 2 3 4; do
  for MS in 0.15 0.25; do
    i=$((i+1))
    export LVI_FORCE_SPLIT_SECS=$FS LVI_VAD_MIN_SILENCE=$MS
    echo "=== round $i: force_split=${FS}s min_silence=${MS}s ===" | tee -a "$CSV.logs"
    bash scripts/night/e2e-once.sh "$i-fs${FS}-ms${MS}" | tee -a "$CSV"
    sleep 2
  done
done

echo "=== 汇总（按 cerr 升序，panic 优先排除）==="
head -1 "$CSV"; tail -n +2 "$CSV" | sort -t, -k5,5 -k6,6n | head -5
