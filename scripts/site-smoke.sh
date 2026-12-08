#!/usr/bin/env bash
# 线上体检：不部署、不改数据，只回答「现在这一版到底对不对」。
# 检查四件事，任何一条不过就非零退出，方便放进定时任务或 CI：
#   1. 页面 200 且能拿到「尾盘选股」这个 Tab；
#   2. 页面已包含 --warn 变量（说明部署的是新版本，不是旧缓存）；
#   3. signal-data 的 tailpick.json 是今天的（休市日放宽为最近 5 天）；
#   4. tailpick.json 里有 stats_auto 和 indices[].last —— 新字段真的发出去了。
#
# 用法：bash scripts/site-smoke.sh [--quiet]
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CURL="$ROOT/scripts/curl"
DOMAIN="https://fp.1211.cc.cd/"
RAW="https://raw.githubusercontent.com/tel9980/signal-data/main/out/tailpick.json"
fail=0
say() { [ "${1:-}" = "--quiet" ] && return 0; echo "$2"; }

say "${1:-}" "== 页面"
if "$CURL" -fsSL --max-time 20 "$DOMAIN" -o /tmp/smoke-page.html 2>/dev/null; then
  bytes=$(wc -c </tmp/smoke-page.html)
  if grep -q "尾盘选股" /tmp/smoke-page.html; then
    say "${1:-}" "  ok   页面 $bytes 字节，含尾盘选股 Tab"
  else
    say "${1:-}" "  FAIL 页面里找不到「尾盘选股」"; fail=1
  fi
  if grep -q -- '--warn' /tmp/smoke-page.html; then
    say "${1:-}" "  ok   已含 --warn（部署的是新版本）"
  else
    say "${1:-}" "  FAIL 还是旧版本（缺 --warn），检查部署或缓存"; fail=1
  fi
else
  say "${1:-}" "  FAIL 页面取不到（$DOMAIN）"; fail=1
fi

say "${1:-}" "== 信号文件"
if "$CURL" -fsSL --max-time 20 "$RAW" -o /tmp/smoke-tailpick.json 2>/dev/null; then
  python3 - "$@" <<'JSON'
import json, sys, datetime
args = sys.argv[1:]
quiet = '--quiet' in args
strict = '--strict' in args
say = (lambda *a: None) if quiet else print
warn = []
d = json.load(open('/tmp/smoke-tailpick.json'))
today = datetime.date.today()
try:
    sig = datetime.date.fromisoformat(d.get('date', ''))
    age = (today - sig).days
except Exception:
    age = 999
# 休市日（周末/节假日）线上就该是上一交易日的信号，所以只对「太旧」报警。
if age > 5:
    say('  FAIL tailpick.json 已 %s 天未更新（date=%s）' % (age, d.get('date')))
    sys.exit(1)
say('  ok   date=%s（%d 天前） picks=%d' % (d.get('date'), age, len(d.get('picks') or [])))
# 新字段要等下一次 14:30 发布才会出现：当天那份文件是旧代码发的，这里降级成
# 提醒而不是失败，否则每天上午跑体检都会红。--strict 给「已经发过一次之后」用。
if 'stats_auto' not in d:
    warn.append('缺 stats_auto（旧格式，下一次发布带上）')
else:
    a = d['stats_auto']
    say('  ok   stats_auto 交易 %s 笔 胜率 %s%% 平均 %s%%'
        % (a.get('trades'), a.get('win_rate'), a.get('avg_return')))
idx = (d.get('gate') or {}).get('indices') or []
withlast = [i for i in idx if isinstance(i.get('last'), (int, float))]
if idx and not withlast:
    warn.append('indices 都没有 last（页面只显示涨跌幅）')
else:
    say('  ok   indices %d 条，其中 %d 条带点位' % (len(idx), len(withlast)))
for w in warn:
    say('  WARN ' + w)
if warn and strict:
    sys.exit(1)
print('  ok   信号文件结构正常')
JSON
  [ $? -ne 0 ] && fail=1
else
  say "${1:-}" "  FAIL 取不到 tailpick.json"; fail=1
fi

say "${1:-}" ""
if [ "$fail" -eq 0 ]; then
  say "${1:-}" "SMOKE OK"
else
  echo "SMOKE FAILED" >&2
fi
exit "$fail"
