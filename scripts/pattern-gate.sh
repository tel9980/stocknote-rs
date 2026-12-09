#!/usr/bin/env bash
# 形态的样本外闸门：同窗口分半 + 真样本外 + 参数网格，三关全过才算可发布。
#
# 存在的理由：`PATTERN_PUBLISHABLE` 是个手写常量，靠人记得「上次测完是不是该改」。
# 这个形态差点被当成真的发出去，就是因为改参数那天没人拦、改完也没人复检。
# 现在它是一条命令 + 一个退出码，可以挂进发布流程。
#
# 用法：
#   scripts/pattern-gate.sh                 # 用 $STOCKNOTE_DB（默认 data/tailpick.db）
#   scripts/pattern-gate.sh /tmp/wh.db 6000 # 指定库与抽样规模
set -uo pipefail
cd "$(dirname "$0")/.."

DB="${1:-${STOCKNOTE_DB:-data/tailpick.db}}"
UNIVERSE="${2:-2000}"
OUT="${PATTERN_GATE_OUT:-data/pattern-gate.json}"
BIN="${STOCKNOTE_BIN:-target/release/stocknote}"
[ -x "$BIN" ] || BIN="target/debug/stocknote"

if [ ! -f "$DB" ]; then
  echo "pattern-gate: no warehouse at $DB — 跳过（不算通过）"
  exit 2
fi

mkdir -p "$(dirname "$OUT")"
"$BIN" pattern-gate --db "$DB" --universe="$UNIVERSE" --out "$OUT"
rc=$?
# 第二个独立窗口：2026H1 的样本外还是同一年，2025H2 才是另一段行情。
# 两个窗口都过才算过——只在一个窗口活着的信号，正是这个闸门要挡的东西。
if [ "$(python3 -c "
import sqlite3,sys
c=sqlite3.connect('$DB')
print(1 if c.execute(\"select count(*) from daily_bars where date<'2025-07-01'\").fetchone()[0]>20000 else 0)
")" = "1" ]; then
  "$BIN" pattern-gate --db "$DB" --universe="$UNIVERSE" \
    --oos-from=2025-07-01 --oos-to=2025-12-31 --out="${OUT%.json}-2025h2.json"
  [ $? -eq 0 ] || rc=1
fi
if [ $rc -eq 0 ]; then
  echo "pattern-gate: PASS — 形态可以发布"
else
  echo "pattern-gate: FAIL — 形态不可发布（结论已写进 $OUT）"
fi
exit $rc
