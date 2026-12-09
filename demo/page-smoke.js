// Page + engine smoke test — the guard that would have caught the 2026-12-05 bug.
//
// It checks three things the browser demo depends on:
//   1. the page script still parses;
//   2. the report clock is passed at the TOP LEVEL of the review() payload
//      (the engine reads `date`/`now` there, never from `cfg`);
//   3. the engine actually honours that date, and derives it from the bars when
//      the caller omits it, so a stale constant can never come back.
//
// Run with: node demo/page-smoke.js  (WASM path overridable via $WASM)

const fs = require('fs');
const path = require('path');

const root = path.resolve(__dirname, '..');
const pagePath = path.join(root, 'demo', 'site', 'index.html');
const wasmPath = process.env.WASM || path.join(root, 'demo', 'site', 'review_engine.wasm');

let failed = 0;
function check(name, ok, detail) {
  if (ok) {
    console.log(`  ok   ${name}`);
  } else {
    failed++;
    console.log(`  FAIL ${name}${detail ? ' — ' + detail : ''}`);
  }
}

// ── 1. page script parses, and wires the clock at the top level ──
const html = fs.readFileSync(pagePath, 'utf8');
const scripts = [...html.matchAll(/<script(?:\s[^>]*)?>([\s\S]*?)<\/script>/g)]
  .map((m) => m[1])
  .filter((s) => s.trim())
  .join('\n');

let parses = true;
try {
  new Function(scripts);
} catch (e) {
  parses = false;
  console.log('  parse error:', e.message);
}
check('page script parses', parses);

check(
  'review() gets a top-level date',
  /review\(\{[^}]*\bdate\s*:/.test(scripts),
  'expected review({...,date:...}) — cfg.date is ignored by the engine'
);

check(
  'no pinned 2026-12-05 anywhere in the page',
  !html.includes('2026-12-05'),
  'a hard-coded report date would silently freeze the report'
);

check(
  'renderTable does not inject CSV text as HTML',
  !/tr\.innerHTML\s*=\s*`[^`]*\$\{r\.(code|name)/.test(scripts),
  'stock names come from user CSV; build cells with textContent'
);

// ── 2. engine honours an explicit date and derives it otherwise ──
(async () => {
  const bytes = fs.readFileSync(wasmPath);
  const { instance } = await WebAssembly.instantiate(bytes, {});
  const { memory, alloc, dealloc, review } = instance.exports;

  const call = (obj) => {
    const b = new TextEncoder().encode(JSON.stringify(obj));
    const p = alloc(b.length);
    new Uint8Array(memory.buffer).set(b, p);
    const packed = review(p, b.length);
    const op = Number(packed >> 32n);
    const ol = Number(packed & 0xffffffffn);
    if (!op || !ol) throw new Error('engine returned an empty result');
    const out = new TextDecoder().decode(new Uint8Array(memory.buffer, op, ol));
    dealloc(p, b.length);
    dealloc(op, ol);
    return JSON.parse(out);
  };

  // 71 bars ending on 2026-12-07 — enough for every moving average.
  const lines = ['date,code,name,open,high,low,close,volume'];
  const end = Date.UTC(2026, 11, 7);
  for (let i = 70; i >= 0; i--) {
    const d = new Date(end - i * 86400000).toISOString().slice(0, 10);
    const px = (10 + Math.sin(i / 5)).toFixed(2);
    lines.push([d, '600000', '测试', 'A', px, px, px, px, '1000'].join(','));
  }
  const csv = lines.join('\n');
  const cfg = { s1: true, s2: true, s3: true, s4: true, volRatio: 1.2, rsiLow: 35, rsiHigh: 70, atrMax: 4.5 };

  const explicit = call({ csv, cfg, date: '2026-12-07', now: '2026-12-07 14:00:00' });
  check(
    'explicit top-level date reaches the report',
    explicit.report.includes('# 每日复盘报告 · 2026-12-07'),
    explicit.report.split('\n')[0]
  );

  const derived = call({ csv, cfg });
  check(
    'missing date falls back to the newest bar, not a constant',
    derived.report.includes('# 每日复盘报告 · 2026-12-07'),
    derived.report.split('\n')[0]
  );

  // A fetch with no abort timer hangs forever on a blocked host — that is how
  // the tail-pick panel got stuck on "加载中…".
  check('page guards fetch with an abort timer', /AbortController/.test(html));
  check('abort timer is actually wired', /setTimeout\(\(\)=>ctl\.abort\(\)/.test(html));
  // Only the helper itself may call fetch(), and it must pass the signal.
  const bare = html.match(/await fetch\(/g) || [];
  check('only the timeout helper calls fetch()', bare.length <= 1);
  check('helper passes the abort signal', /await fetch\(url,\{signal:ctl\.signal\}\)/.test(html));

  // A degraded board feed mixes concept boards into the industry pool, which
  // silently turns the strategy into "buy yesterday's limit-ups". The page must
  // refuse to present picks in that state.
  check('degraded run suppresses the pick table', /if\(d\.degraded===true\)\{[\s\S]{0,500}?本次不给出选股结果/.test(html));

  // health.json is the only way a silent 14:30 failure differs from "no signal
  // today" — if the page stops reading it, failures go back to being invisible.
  check('page reads health.json', /health\.json/.test(html) && /healthNote/.test(html));
  check('health note has its own timeout', /fetchJson\(u,4000\)/.test(html));
  // The browser export is the input surface; the CLI importer is the sink.
  check('pattern picks get their own block',
  html.includes('id="tp-pattern"') && html.includes('function renderPattern'),
  'a 20-session hold must not look like a next-day pick');
check('pattern block states the holding period',
  /持有 '\+rows\[0\]\.hold_days\+' 个交易日/.test(html),
  'the reader has to know it is not a next-day sell');
check('pattern block is reset between loads',
  /tp-pattern'\)\.style\.display='none'/.test(html),
  'stale candidates must not survive a reload');
check('page documents the fills import command', /tailpick-import-fills --file/.test(html));

  // 14:55 re-price: a separate artefact that must never block the page, and
  // must never be shown for a different trading day.
  check('page reads the check artefact', /tailpick-check\.json/.test(html));
  check('check fetch is bounded', /fetchJson\(u,4000\)/.test(html));
  check('check rows are keyed by code and date-guarded', /lastChecks\[String\(r\.code\)\]=r/.test(html) && /String\(c\.date\)!==dstr/.test(html));
  check('drift beyond the warn band is highlighted', /ck\.verdict!=='ok'/.test(html));
  check('pick table grew a check column', /<th>复核价<\/th>/.test(html) && /colSpan=17/.test(html));

  // Fundamental landmines: the veto must be visible, otherwise a name that
  // vanished from the list looks like a bug rather than a decision.
  check('page renders the blacklist block', /function renderBlacklist\(/.test(html) && /id="tp-black"/.test(html));
  check('blacklist names the removed stocks', /排除 '\+hard\.length\+' 只/.test(html));
  check('soft warnings are shown but not dropped', /\[仅提示\]/.test(html) && /r\.hard===true/.test(html));
  check('blacklist block is cleared on reset', /tp-black'\)\.style\.display='none'/.test(html));

  // The banner is the only place that says what to DO, so it must exist and
  // must cover the empty / gated / degraded cases rather than only the happy one.
  check('page has an action banner', /id="tp-todo"/.test(html) && /function renderTodo\(/.test(html));
  check('banner covers gated and empty cases', /今天不交易/.test(html) && /空仓等下一个交易日/.test(html));
  check('banner is cleared on reset', /tp-todo'\)\.style\.display='none'/.test(html));

  // The heat strip exists to stop the page implying one fixed strategy is best:
  // the two families alternate, so it must name the current one and say so.
  // The exit rule is a measured horizon, not the "sell tomorrow" convention.
  check('pick table shows the holding period', /<th>持有<\/th>/.test(html) && /p\.hold_days/.test(html));
  check('banner says the exit is not next day', /到期再卖（不是次日）/.test(html));

  check('page renders the strategy heat strip', /id="tp-heat"/.test(html));
  check('heat strip is populated from tailpick.json', /renderHeat\(d\)/.test(html));
  check('heat strip refuses to pose as a forecast', /不代表接下来还是它/.test(html));
  check('heat strip is cleared on reset', /tp-heat'\)\.style\.display='none'/.test(html));

check(
  'heat strip says it was tested and failed as a filter',
  /已回测验证/.test(html) && /别当过滤器/.test(html)
);

// 2026-12-08 的教训：三只票里两只封在涨停板，页面却显示漂移 0.00%，看起来
// 最稳。买不买得到，比买哪只更早决定结果。
check('sealed limit-ups get their own verdict', /ck\.verdict==='sealed'/.test(html) && /封涨停 /.test(html));
check('banner repeats the warnings from the signal file', /Array\.isArray\(d\.warnings\)/.test(html));
check('signal price shows how much it already ran', /p\.chg_pct/.test(html) && /14:30 买入即追高/.test(html));
check('pattern block explains an empty scan instead of hiding it', /d\.pattern_note/.test(html) && /今天没有命中的票/.test(html));

// 曲线：平均值会被一两笔极端交易骗，累计线能看出是不是靠一笔救回来的。
check('page draws the settled-trade curve', /id="tp-history"/.test(html) && /function renderHistory\(/.test(html));
check('curve is built as SVG, not innerHTML', /createElementNS\('http:\/\/www\.w3\.org\/2000\/svg'/.test(html));
check('curve is cleared on reset', /tp-history'\)\.style\.display='none'/.test(html));

// 成交：只在浏览器里填，跨日仓位/行业上限读的数据库永远是 0，两道风控等于没装。
check('fills are also pushed to the local DB', /\/api\/tailpick\/fills/.test(html) && /function tpPushFill\(/.test(html));
check('fills are read back from the DB, not only localStorage', /function tpLoadFills\(/.test(html));
check('local API base is configurable and defaults to loopback', /FILL_API_DEFAULT='http:\/\/127\.0\.0\.1:/.test(html));

// 形态：样本外被否掉之后，页面上不能再摆一排候选票。
check('disproven pattern shows its verdict instead of picks', /d\.pattern_publishable===false/.test(html) && /不发候选/.test(html));

// 漏斗：少票要能解释，不然「今天怎么只有 2 只」只能靠猜。
check('page explains the funnel instead of just showing fewer picks', /function renderFunnel\(/.test(html) && /id="tp-funnel"/.test(html));
check('page keeps yesterday\'s signals visible', (() => {
  return html.includes('id="tp-yesterday"')
    && html.includes('function renderYesterday(')
    && /if\(!isToday\)\{[\s\S]{0,120}renderYesterday\(d\)/.test(html);
})(), 'stale file must not erase what to do with yesterday\'s buys');

check('funnel names each filter layer', /板块\/ST\/退市/.test(html) && /超总仓位/.test(html) && /超行业上限/.test(html));
console.log(failed ? `\n❌ page smoke FAILED (${failed})` : '\n✅ page smoke PASSED');
  process.exit(failed ? 1 : 0);
})();
