#!/usr/bin/env bash
# 尾盘选股 14:30 定时任务：跑分析 → 生成 tailpick.json → 推送到 signal-data。
# 由 DSH schedule 在每个交易日 14:30 触发；幂等，同日重跑更新 tailpick.json。
set -euo pipefail

export PATH=/root/.cargo/bin:/root/.dsh/bin:$PATH
# in-repo curl shim (system has no curl; the old /tmp/bin copy could be wiped)
export STOCKNOTE_CURL="$(cd "$(dirname "$0")" && pwd)/curl"
export CARGO_HOME=/root/.cargo RUSTUP_HOME=/root/.rustup CARGO_TARGET_DIR=/root/.cargo/target
export GH_TOKEN="$(grep -oP '(?<=^GITHUB_TOKEN=).*' /root/.dsh/.env | head -1)"

ROOT=/workspace/stocknote-rs
DATA=/tmp/signal-data-tailpick
DB="${TAILPICK_DB:-/workspace/stocknote-rs/data/tailpick.db}"
LOCK=/tmp/tailpick-publish.lock

mkdir -p "$(dirname "$DB")"

# --- health reporting -------------------------------------------------------
# Every run, successful or not, leaves out/health.json in signal-data. Without
# it a silent 14:30 failure looks identical to "no signal today": the page just
# shows yesterday's file and nobody knows whether the job even ran.
# /tmp survives between runs, so a clone left over from yesterday would be
# behind origin and every push would be rejected as non-fast-forward. Drop it
# once per run; ensure_clone then clones exactly once.
rm -rf "$DATA"
ensure_clone() {
  if [ ! -d "$DATA/.git" ]; then
    rm -rf "$DATA"
    git clone --depth 1 -q https://github.com/tel9980/signal-data.git "$DATA" || return 1
  fi
}

health_json() { # status stage message
  python3 - "$1" "$2" "$3" "${4:-}" <<'HEALTH'
import json, sys, datetime
status, stage, message, extra = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
now = datetime.datetime.now().astimezone()
rec = {
    "updated": now.isoformat(timespec="seconds"),
    "date": now.strftime("%Y-%m-%d"),
    "status": status,
    "stage": stage,
    "message": message,
}
if extra:
    try:
        rec.update(json.load(open(extra)))
    except Exception:
        pass
print(json.dumps(rec, ensure_ascii=False, indent=2))
HEALTH
}

push_health() { # status stage message
  ensure_clone || { echo "NOTE: health 上报失败（clone 失败）"; return 0; }
  health_json "$1" "$2" "$3" "${4:-}" > "$DATA/out/health.json"
  (
    cd "$DATA" || exit 0
    git config user.name  "tailpick-bot"
    git config user.email "tailpick-bot@users.noreply.github.com"
    git add out/health.json
    # `git diff --cached --quiet && exit 0` would skip the commit on exactly
    # the run that has something to commit (quiet exits 1 when staged changes
    # exist), so branch explicitly instead.
    if git diff --cached --quiet; then
      exit 0
    fi
    git commit -q -m "chore: 尾盘选股 health $1 @ $(date +%H:%M)"
    git push -q origin main
  ) || echo "NOTE: health 上报推送失败（不影响主流程）"
  return 0
}

# P2-11: one publish at a time; a second 14:30 trigger must not race the clone.
exec 9>"$LOCK"
if ! flock -n 9; then
  echo "SKIP: another tailpick-publish is running"
  exit 0
fi

# Manual kill switch. Checked before anything else, because "stop publishing
# right now" is the one instruction that must never wait for an analysis run.
HALT_FILE="${TAILPICK_HALT:-$(dirname "$DB")/HALT.json}"
if [ -f "$HALT_FILE" ]; then
  REASON="$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1])).get("reason","手动暂停"))' "$HALT_FILE" 2>/dev/null || echo 手动暂停)"
  echo "HALTED: $REASON"
  push_health "halted" "manual" "$REASON"
  exit 0
fi

# 14:55 复核价模式：把当天信号按最新价再报一次，用来决定"还追不追"。
# 只写 out/tailpick-check.json，不碰 tailpick.json，也不改库里的信号。
if [ "${1:-}" = "--check" ]; then
  cd "$ROOT"
  if ! cargo run -q -p stocknote-cli -- tailpick-check --db "$DB" --out /tmp/tailpick-check.json; then
    echo "SKIP: 复核价生成失败，保留上一版"
    exit 0
  fi
  if [ ! -s /tmp/tailpick-check.json ]; then
    echo "SKIP: 今日无信号，无需复核"
    exit 0
  fi
  ensure_clone || { echo "ERROR: clone failed" >&2; exit 1; }
  cp /tmp/tailpick-check.json "$DATA/out/tailpick-check.json"
  cd "$DATA"
  git config user.name  "tailpick-bot"
  git config user.email "tailpick-bot@users.noreply.github.com"
  git add out/tailpick-check.json
  if ! git diff --cached --quiet; then
    git commit -q -m "chore: 尾盘选股复核价 $(date +%F\ %H:%M)"
    git push -q origin main || { echo "ERROR: check push failed" >&2; exit 1; }
    echo "OK: tailpick-check.json pushed to signal-data"
  else
    echo "OK: 复核价无变化，跳过推送"
  fi
  exit 0
fi

# 0) 交易日/节假日闸门：用腾讯实时指数行情自带的时间戳(f30, YYYYMMDDHHMMSS)
# 判断今天是否开市；休市时静默退出，不覆盖已有信号。
TODAY="$(date +%F)"
SHIM="$(cd "$(dirname "$0")" && pwd)/curl"
QUOTE_FILE="$(mktemp)"
"$SHIM" -fsSL --max-time 20 'https://qt.gtimg.cn/q=sh000001' -o "$QUOTE_FILE" 2>/dev/null || true
QD="$(python3 -c '
import sys
s=open(sys.argv[1],"rb").read().decode("gbk","ignore")
try:
    v=s.split("="+chr(34))[1].split(chr(34))[0].split("~")[30]
    print(v[:8])
except Exception:
    print("")
' "$QUOTE_FILE" 2>/dev/null || true)"
rm -f "$QUOTE_FILE"
COMPACT="$(date +%Y%m%d)"
if [ "${QD}" != "${COMPACT}" ]; then
  echo "SKIP: 腾讯行情时间 ${QD:-none}，今天 ${COMPACT}（非交易日/行情未更新）"
  exit 0
fi

# 0.5) 每日快照：settles 表只存在本地，文件丢了记分板就没了。
# VACUUM INTO 是 WAL 库唯一一致的拷贝方式；保留最近 7 份。
if [ -f "$DB" ]; then
  BK_DIR="$(dirname "$DB")/backups"
  mkdir -p "$BK_DIR"
  if cargo run -q -p stocknote-cli -- backup --db "$DB" --out "$BK_DIR/tailpick-$(date +%Y%m%d).db" >/dev/null 2>&1; then
    ls -1t "$BK_DIR"/tailpick-*.db 2>/dev/null | tail -n +8 | while read -r old; do rm -f "$old"; done
    echo "OK: 数据库快照 $(date +%Y%m%d)"
  else
    echo "NOTE: 数据库快照失败（不影响主流程）"
  fi
fi

# 1) 跑分析，产出 JSON（信号落到本地 DB，供 tailpick-show/tailpick-fill 统计）
cd "$ROOT"
# The live index/breadth feeds are the only rate-limited calls. A single 429 at
# 14:30 used to mark the whole run stale and block publishing for the day, so
# retry once before giving up.
run_analysis() {
  cargo run -q -p stocknote-cli -- tailpick --db "$DB" --out /tmp/tailpick.json --force
}
# 0) 底部放量回踩要全市场「昨天」的日线，本地仓库里得有。补一次昨天的盘后包：
#    一个请求、约 3 秒，缺了才跑。失败不阻塞主流程——没有仓库就没有这一块，
#    而不是让整次发布失败。
if command -v cargo >/dev/null 2>&1; then
  YDAY="$(date -d '7 days ago' +%F)"
  if ! python3 - "$DB" "$YDAY" <<'HASBAR' ; then
import sqlite3, sys
db, yday = sys.argv[1], sys.argv[2]
try:
    c = sqlite3.connect(db)
    n = c.execute("select count(*) from daily_bars where date >= ?", (yday,)).fetchone()[0]
    sys.exit(0 if n > 0 else 1)
except Exception:
    sys.exit(1)
HASBAR
    cargo run -q -p stocknote-cli -- tdx-sync --db "$DB" --from="$YDAY" --to="$(date +%F)" \
      || echo "NOTE: 日线仓库没更新上（底部放量回踩这块会是空的）"
  fi
fi

run_analysis
is_stale() {
  python3 - <<'STALECHK'
import json
try:
    print('1' if json.load(open('/tmp/tailpick.json')).get('stale') else '0')
except Exception:
    print('1')
STALECHK
}
if [ "$(is_stale)" = "1" ]; then
  echo "NOTE: 首次拉取实时数据失败，3 秒后重试一次"
  cp /tmp/tailpick.json /tmp/tailpick.first.json
  sleep 3
  run_analysis || true
  # Keep whichever attempt is fresher: a retry that comes back worse (throttled
  # sectors, 0 picks) must not replace a usable first pass.
  if [ "$(is_stale)" = "1" ]; then
    if [ -s /tmp/tailpick.first.json ]; then
      cp /tmp/tailpick.first.json /tmp/tailpick.json
      echo "NOTE: 重试结果更差，回退到首次结果"
    fi
  fi
fi
python3 -m json.tool /tmp/tailpick.json >/dev/null || { echo "ERROR: generated JSON invalid"; exit 1; }

# Strategy heat: momentum and mean reversion take turns, so the useful thing to
# show at 14:30 is which family has been working lately. This is context for a
# human, not a forecast — a failed heat run must not block the signal.
if cargo run -q -p stocknote-cli -- tailpick-heat --universe=60 --lookback=20 --hold=5 --out=/tmp/heat.json >/dev/null 2>&1; then
  python3 - <<'HEATMERGE'
import json
try:
    d = json.load(open('/tmp/tailpick.json'))
    h = json.load(open('/tmp/heat.json'))
except Exception as e:
    print('HEAT: skipped (%s)' % e); raise SystemExit(0)
d['heat'] = {'end': h.get('end'), 'lookback': h.get('lookback'),
             'hold_days': h.get('hold_days'), 'verdict': h.get('verdict'),
             'rows': h.get('rows', [])}
json.dump(d, open('/tmp/tailpick.json','w'), ensure_ascii=False, indent=2)
print('HEAT: %s' % h.get('verdict'))
HEATMERGE
else
  echo "HEAT: run failed, publishing without it"
fi

# P0-3: freshness gate. A rate-limited run still produces *valid* JSON with
# zero sectors, zero picks and stale=true; publishing that would wipe a good
# signal set and show an empty board. Refuse and keep the last good version.
GATE_MSG="$(python3 - "$TODAY" <<'JSONGATE'
import json, sys
today = sys.argv[1]
d = json.load(open('/tmp/tailpick.json'))
problems = []
if d.get('date') != today:
    problems.append("date=%s != today %s" % (d.get('date'), today))
if d.get('stale'):
    problems.append('stale=true (snapshot fallback, not live data)')
if d.get('degraded'):
    # Sector board feed down: the candidate pool comes from the local snapshot,
    # which mixes concept boards into industries (yesterday's 连板 ended up in
    # the list). Publishing that is worse than publishing nothing.
    problems.append('degraded=true (板块非实时，候选池来自本地快照)')
picks = d.get('picks') or []
gate = d.get('gate') or {}
if gate.get('ok') and not picks:
    problems.append('gate open but 0 picks')
print('; '.join(problems))
JSONGATE
)"
if [ -n "$GATE_MSG" ]; then
  echo "SKIP: 数据不完整，保留上一版信号 — $GATE_MSG"
  cp /tmp/tailpick.json "/tmp/tailpick.rejected.$(date +%Y%m%d%H%M%S).json"
  push_health "skip" "gate" "$GATE_MSG" /tmp/tailpick.json
  exit 0
fi

# 2) 推送到 signal-data 的 out/tailpick.json（浅克隆，只改这一个文件）
ensure_clone || { echo "ERROR: clone failed" >&2; exit 1; }
cp /tmp/tailpick.json "$DATA/out/tailpick.json"
# 基本面排雷清单：业绩爆雷 + 临近解禁。单独一个文件，失败不影响主信号发布。
if cargo run -q -p stocknote-cli -- tailpick-blacklist --out /tmp/blacklist.json >/dev/null 2>&1; then
  cp /tmp/blacklist.json "$DATA/out/blacklist.json"
  echo "OK: blacklist.json $(python3 -c 'import json;print(len(json.load(open("/tmp/blacklist.json"))["entries"]))') 只"
else
  echo "NOTE: 基本面排雷清单生成失败，本次只发信号"
fi
health_json "ok" "publish" "" /tmp/tailpick.json > "$DATA/out/health.json"
cd "$DATA"
git config user.name  "tailpick-bot"
git config user.email "tailpick-bot@users.noreply.github.com"
git add out/tailpick.json out/health.json
[ -f "$DATA/out/blacklist.json" ] && git add out/blacklist.json
if ! git diff --cached --quiet; then
  git commit -q -m "chore: 尾盘选股信号 $(date +%F\ %H:%M)"
  if ! git push -q origin main; then
    echo "ERROR: tailpick.json push failed" >&2
    exit 1
  fi
  echo "OK: tailpick.json + health.json pushed to signal-data"
else
  echo "OK: tailpick.json unchanged, skip push"
fi
