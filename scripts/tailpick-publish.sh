#!/usr/bin/env bash
# 尾盘选股 14:30 定时任务：跑分析 → 生成 tailpick.json → 推送到 signal-data。
# 由 DSH schedule 在每个交易日 14:30 触发；幂等，同日重跑更新 tailpick.json。
set -euo pipefail

# 所有相对路径（data/tailpick.db、scripts/curl）都以仓库根为基准：cron 的 cwd
# 是 /root，不钉住 ROOT 的话 DB 会落到 /root/data/tailpick.db，一次都不报错，
# 只是库越跑越空。
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

export PATH=/root/.cargo/bin:/root/.dsh/bin:$PATH
# in-repo curl shim (system has no curl; the old /tmp/bin copy could be wiped)
export STOCKNOTE_CURL="$ROOT/scripts/curl"
export CARGO_HOME=/root/.cargo RUSTUP_HOME=/root/.rustup CARGO_TARGET_DIR=/root/.cargo/target
GH_TOKEN="$(grep -oP '(?<=^GITHUB_TOKEN=).*' /root/.dsh/.env 2>/dev/null | head -1 || true)"
if [ -z "$GH_TOKEN" ]; then
  echo "WARN: /root/.dsh/.env 里没有 GITHUB_TOKEN，推送大概率失败" >&2
fi
export GH_TOKEN

# 让本进程里所有 git clone/push 自动带上 token。之前的版本只 export 了 GH_TOKEN,
# 却没有任何 credential helper 去消费它 —— 能推成功纯粹是靠本机缓存的凭证还没
# 过期；缓存一清就成了 "could not read Username for 'https://github.com'"(12-10
# 就是这么挂的)。GIT_CONFIG_* 是进程级注入,不写全局配置、不留凭据文件。
if [ -n "$GH_TOKEN" ]; then
  export GIT_CONFIG_COUNT=1
  export GIT_CONFIG_KEY_0=credential.helper
  export GIT_CONFIG_VALUE_0="!f() { echo username=x-access-token; echo password=$GH_TOKEN; }; f"
fi

DATA=/tmp/signal-data-tailpick
DB="${TAILPICK_DB:-$ROOT/data/tailpick.db}"
LOCK=/tmp/tailpick-publish.lock
RUN_LOG=/tmp/tailpick-run.log

mkdir -p "$(dirname "$DB")"

# 预编译二进制优先：`cargo run` 每次都要先校验整个 workspace 的指纹，冷启动
# 十几秒；14:30 这一分钟里能省就省。源码比二进制新时才回退到 cargo run。
BIN="$CARGO_TARGET_DIR/release/stocknote"
cargo_run() {
  if [ -x "$BIN" ] && [ -z "$(find "$ROOT/crates" "$ROOT/apps" -newer "$BIN" -name '*.rs' -print -quit 2>/dev/null)" ]; then
    "$BIN" "$@"
  else
    # 回退也必须 release：debug 下 400 只票的分析要跑好几分钟，而 14:30 到
    # 14:55 复核之间只有 25 分钟。
    cargo run --release -q -p stocknote-cli -- "$@"
  fi
}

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

# 只取几个标量计数，不要把整份 tailpick.json 塞进 health.json：那个文件以前
# 有一百多 KB，面板每次刷新都要先下载一遍完整信号表才能读到一行状态。
health_json() { # status stage message
  python3 - "$1" "$2" "$3" "${4:-}" <<'HEALTH'
import json, sys, datetime, os
status, stage, message, extra = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
now = datetime.datetime.now().astimezone()
rec = {
    "updated": now.isoformat(timespec="seconds"),
    "date": now.strftime("%Y-%m-%d"),
    "status": status,
    "stage": stage,
    "message": message,
}
db = os.environ.get("WAREHOUSE_DB", "")
if db:
    try:
        import sqlite3
        c = sqlite3.connect(db)
        last = c.execute("select coalesce(max(date),'') from daily_bars").fetchone()[0]
        if last:
            lag = (now.date() - datetime.date.fromisoformat(last)).days
            # 周五收盘到周一开盘本来就隔 3 天，超过 4 天才算真落后。
            rec["warehouse"] = {"last": last, "lag_days": lag, "stale": lag > 4}
    except Exception:
        pass
if extra:
    try:
        sig = json.load(open(extra))
        rec["signals"] = {
            "date": sig.get("date"),
            "gate_ok": bool((sig.get("gate") or {}).get("ok")),
            "sectors": len(sig.get("sectors") or []),
            "picks": len(sig.get("picks") or []),
            "degraded": bool(sig.get("degraded")),
            "stale": bool(sig.get("stale")),
            "warnings": sig.get("warnings") or [],
            "pattern_picks": len(sig.get("pattern_picks") or []),
            "pattern_note": sig.get("pattern_note") or "",
        }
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
    # exist), so branch explicitly.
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
  if ! cargo_run tailpick-check --db "$DB" --out /tmp/tailpick-check.json; then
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
SHIM="$ROOT/scripts/curl"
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

# 0.5) 快照：settles 表只存在本地，文件丢了记分板就没了。
# 每天只备 tailpick 三张表（几十 KB），周日的整库备份（约 195MB）保留 4 份：
# 用 195MB×7 去保护一张 20KB 的记分板没有意义，真正需要的是能撑住磁盘满的
# 小副本 + 一份能整库回滚的周备份。
if [ -f "$DB" ]; then
  BK_DIR="$(dirname "$DB")/backups"
  mkdir -p "$BK_DIR"
  if cargo_run backup --db "$DB" --lite --out "$BK_DIR/tailpick-$(date +%Y%m%d)-lite.db" >/dev/null 2>&1; then
    ls -1t "$BK_DIR"/tailpick-*-lite.db 2>/dev/null | tail -n +8 | while read -r old; do rm -f "$old"; done
    echo "OK: 数据库快照(lite) $(date +%Y%m%d)"
  else
    echo "NOTE: 数据库快照失败（不影响主流程）"
  fi
  # 老版本每天存一份整库（187MB/份）。新方案上线后它们只该留最近一份，
  # 否则和 lite 并存会把磁盘慢慢吃掉。
  # 注意：`ls ... | tail -n +2 | while read` 在 set -euo pipefail 下，glob 无匹配
  # 时 ls 失败(2) 会让整条管道失败 → 脚本在真正分析之前就 exit 2（12-09 上午
  # 就栽在这）。用 glob 数组 + ${var:-} 把「没有老文件」变成正常的 no-op。
  shopt -s nullglob
  old_full=("$BK_DIR"/tailpick-[0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9].db)
  shopt -u nullglob
  if [ "${#old_full[@]}" -gt 1 ]; then
    printf '%s\n' "${old_full[@]}" | sort -r | tail -n +2 | while IFS= read -r old; do rm -f "$old"; done
  fi
  if [ "$(date +%u)" = "7" ]; then
    if cargo_run backup --db "$DB" --out "$BK_DIR/full-$(date +%Y%m%d).db" >/dev/null 2>&1; then
      ls -1t "$BK_DIR"/full-*.db 2>/dev/null | tail -n +5 | while read -r old; do rm -f "$old"; done
      echo "OK: 整库快照(周日) $(date +%Y%m%d)"
    else
      echo "NOTE: 整库快照失败（不影响主流程）"
    fi
  fi
fi

# 1) 跑分析，产出 JSON（信号落到本地 DB，供 tailpick-show/tailpick-fill 统计）
# The live index/breadth feeds are the only rate-limited calls. A single 429 at
# 14:30 used to mark the whole run stale and block publishing for the day, so
# retry once before giving up.
# 输出写进日志文件再打出来：直接 `cargo run` 时，一个编译错误或 panic 会被
# 后面的 json.tool 抢先报成「生成的 JSON 无效」，真正的病因看不到。
run_analysis() {
  if cargo_run tailpick --db "$DB" --out /tmp/tailpick.json --force 2>&1 | tee "$RUN_LOG"; then
    return 0
  fi
  echo "ERROR: 分析进程失败，日志尾部：" >&2
  tail -n 20 "$RUN_LOG" >&2
  return 1
}
# 0) 底部放量回踩要全市场日线，本地仓库得跟到大盘最后一根 K 线。
#
#    这里原先的守卫是「近 7 天有没有行」，结果只要窗口里有一行就永远跳过：
#    仓库停在 2026-12-04，12-07 / 12-08 的盘后包明明就在服务器上，三天没人发现。
#    「有没有数据」和「数据是不是最新的」是两个问题，守卫问错了那个。
#
#    改成从 max(date) 起无条件补。已经最新时只会多请求 1-2 个日期（404 直接跳过），
#    约 3 秒；落后时一次补齐。失败仍然不阻塞主流程——没有仓库就没有这一块，
#    而不是让整次发布失败。
export WAREHOUSE_DB="$DB"
if command -v cargo >/dev/null 2>&1; then
  LAST_BAR="$(python3 - "$DB" <<'LASTBAR'
import sqlite3, sys
try:
    c = sqlite3.connect(sys.argv[1])
    print(c.execute("select coalesce(max(date),'') from daily_bars").fetchone()[0] or "")
except Exception:
    print("")
LASTBAR
)"
  # 仓库是空的就从 10 天前起补，别一次拉半年。
  SYNC_FROM="${LAST_BAR:-$(date -d '10 days ago' +%F)}"
  echo "WAREHOUSE: last=$LAST_BAR sync_from=$SYNC_FROM"
  cargo_run tdx-sync --db "$DB" --from="$SYNC_FROM" --to="$(date +%F)" 2>&1 | tail -n 3 \
    || echo "NOTE: 日线仓库没更新上（底部放量回踩这块可能滞后）"
fi

run_analysis || { push_health "error" "analyze" "分析进程失败"; exit 1; }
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
if cargo_run tailpick-heat --universe=60 --lookback=20 --hold=5 --out=/tmp/heat.json >/dev/null 2>&1; then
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

# 形态闸门的结论来自一次真实回测，不是手写常量。文件在、且不超过 30 天，
# 就以它为准覆盖 pattern_publishable —— 页面写「不可发布」的依据必须是跑出来
# 的结果，不是我记得上次测完是什么。
python3 - <<'PATTERNMERGE'
import json, os, datetime
src = 'data/pattern-gate.json'
try:
    g = json.load(open(src))
    d = json.load(open('/tmp/tailpick.json'))
except Exception as e:
    print('PATTERN-GATE: skipped (%s)' % e); raise SystemExit(0)
gen = (g.get('generated') or '')[:10]
try:
    age = (datetime.date.today() - datetime.date.fromisoformat(gen)).days
except Exception:
    age = 999
if age > 30:
    print('PATTERN-GATE: stale (%s, %d days) — keeping built-in verdict' % (gen, age))
    raise SystemExit(0)
d['pattern_publishable'] = bool(g.get('passed'))
d['pattern_verdict'] = ('闸门通过：%s' % g.get('verdict')) if g.get('passed') else ('闸门未通过：%s' % g.get('verdict'))
json.dump(d, open('/tmp/tailpick.json','w'), ensure_ascii=False, indent=2)
print('PATTERN-GATE: %s (%s)' % ('PASS' if g.get('passed') else 'FAIL', gen))
PATTERNMERGE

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
    # 说清楚为什么没票：全封在涨停板上和「今天没有符合条件的票」是两件事，
    # 前者是市场不给机会，后者是模型没意见。
    warns = d.get('warnings') or []
    problems.append('gate open but 0 picks' + ('（' + '；'.join(warns) + '）' if warns else ''))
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

# 缩水闸门：同日重跑（手动补跑、或 14:30 之后又触发一次）时，收盘后的价格与
# 盘中不同，选出来的票可能更少。线上已经在展示的 3 只被替换成 2 只，等于用
# 事后数据抹掉了一条已经公示的信号。同日只允许「不减少」，减少就保留上一版。
SHRINK_MSG="$(python3 - "$DATA/out/tailpick.json" /tmp/tailpick.json <<'SHRINK'
import json, sys
old_p, new_p = sys.argv[1], sys.argv[2]
try:
    old = json.load(open(old_p))
except Exception:
    print(''); raise SystemExit(0)
try:
    new = json.load(open(new_p))
except Exception:
    print('new JSON unreadable'); raise SystemExit(0)
if old.get('date') != new.get('date'):
    print(''); raise SystemExit(0)
# 大盘闸门关闭（今天不交易）是必须发布的状态变化：票数从 3 变 0 是结论，
# 不是缩水。只有「仍然开仓、却比线上少」才拦。
if not (new.get('gate') or {}).get('ok'):
    print(''); raise SystemExit(0)
o, n = len(old.get('picks') or []), len(new.get('picks') or [])
if n < o:
    print('同日重跑会缩水：线上 %d 只 -> 本次 %d 只（保留线上版）' % (o, n))
SHRINK
)"
if [ -n "$SHRINK_MSG" ]; then
  echo "SKIP: 不覆盖已公示信号 — $SHRINK_MSG"
  push_health "skip" "shrink" "$SHRINK_MSG" /tmp/tailpick.json
  exit 0
fi

cp /tmp/tailpick.json "$DATA/out/tailpick.json"
# 基本面排雷清单：业绩爆雷 + 临近解禁。单独一个文件，失败不影响主信号发布。
if cargo_run tailpick-blacklist --out /tmp/blacklist.json >/dev/null 2>&1; then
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
# `[ -f x ] && git add x` 在 set -e 下是致命写法：文件不存在时整条语句返回 1，
# 脚本当场退出，连 push 都轮不到。
if [ -f "$DATA/out/blacklist.json" ]; then
  git add out/blacklist.json
fi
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

# 3) 回读校验：push 成功不等于内容就是我们要发的那份（浅克隆、并发、分支保护
#    都可能让 push 静默变成「无事发生」）。读一遍远端分支上的文件，确认日期和
#    票数都对得上，才算发布成功。
python3 - "$DATA" <<'VERIFY'
import json, subprocess, sys
data = sys.argv[1]
try:
    raw = subprocess.check_output(
        ["git", "-C", data, "show", "origin/main:out/tailpick.json"], text=True
    )
    remote = json.loads(raw)
    local = json.load(open('/tmp/tailpick.json'))
except Exception as e:
    print('ERROR: 回读校验失败 (%s)' % e)
    raise SystemExit(1)
rp, lp = len(remote.get('picks') or []), len(local.get('picks') or [])
if remote.get('date') != local.get('date') or rp != lp:
    print('ERROR: 远端与本次不一致 date=%s/%s picks=%d/%d'
          % (remote.get('date'), local.get('date'), rp, lp))
    raise SystemExit(1)
print('OK: 远端已确认 date=%s picks=%d updated=%s'
      % (remote.get('date'), rp, remote.get('updated')))
VERIFY
