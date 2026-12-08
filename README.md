# stocknote-rs

全 Rust 版股票笔记内核：把 Flutter 版 `stock_notes` 的数据结构（Drift v14）、行情协议、买卖条件判定逐字搬到 Rust，并复用通过录制-重放门禁的复盘引擎。

## 状态

- 工作区：`model / db / quote / review / condition / import / signal / web` 八个 crate + `stocknote` CLI。
- Web shell：`stocknote serve` 起一个本地（127.0.0.1）HTTP 服务，零新依赖（std::net 手写 HTTP/1.1），提供股票/笔记读写与复盘引擎 API 与一个自包含页面。
- 复盘引擎通过 **13 组 golden 行为逐字节门禁**（来自 astock-review-kit）。
- SQLite 层兼容 `stocknotes_*.db`（v14 schema，TEXT 字段原样保留；DateTime 兼容 INTEGER ms、数字串与 DATETIME 文本）。
- 行情层是 `qs_api.dart` 的纯 Rust 端口（GBK 解码、代码前缀、A/HK/US 字段映射），`stocknote quote 600000 00700` 通过 curl 拉实时数据，带 15s 进程内 TTL 缓存。
- 条件判定 = Dart `ConditionStatus` bitmask 与 `_setVarCondition` 的精确端口。
- Signal 数据源：从你自己的 `tel9980/signal-data` 拉静态 JSON（现价、标签、台账、指数），可把现价批量写回 DB、把台账/量化标签生成 Quill 笔记。
- 健壮性：`ensure_schema` 每次打开幂等补表；现价批量写入走单事务（全成或全败）；CLI 错误统一走 `Result`（无裸 `expect`）；复盘引擎对畸形 CSV 返回空而非 panic；Web 请求按 Content-Length 读体、前端 `textContent` 防 XSS。

## 本地构建

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release -p stocknote-cli
./target/release/stocknote init --db /tmp/demo.db
./target/release/stocknote list --db /tmp/demo.db
./target/release/stocknote quote 600000 00700   # 实时行情（curl 子进程）
./target/release/stocknote review tests/sample.csv
```

`cargo test` 中的 `stocknote-review::gate` 会重放 `golden/recordings.json`，任何行为漂移都会让测试失败（rust-anything gate 语义）。

## Signal 数据源（来自 tel9980/signal-data）

```bash
# 拉取最新静态 JSON 到本地缓存（默认 raw.githubusercontent.com/tel9980/signal-data/main/out/）
stocknote signal-fetch --dir /tmp/sig-cache

# 把 px.json 里的现价批量写回 DB（仅更新 current_price，保留市值/PE/PB，重算三条件，单事务）
stocknote signal-px --dir /tmp/sig-cache --db /tmp/demo.db --near 0.03

# 先看差异、不写库（列出每只票 old->new 现价与条件位变化）
stocknote signal-px --dir /tmp/sig-cache --db /tmp/demo.db --dry-run

# 把 ledger.json 的研判台账写成一条 Quill 笔记
stocknote signal-ledger --dir /tmp/sig-cache --db /tmp/demo.db

# 把 quant-tags.json 的量化标签写成一条 Quill 笔记（--codes 可只保留持仓）
stocknote signal-tags --dir /tmp/sig-cache --db /tmp/demo.db --codes=688656,300026

# 预览任意缓存 JSON
stocknote signal-show ledger.json --dir /tmp/sig-cache --limit 30
```

## 尾盘选股（tailpick · 14:30）

每交易日 14:30 跑一次：大盘大跌闸门 → Top3 热点板块 → Top3 个股，信号落本地 DB，并发布 `tailpick.json` 到 signal-data；fp.1211.cc.cd 的「尾盘选股」Tab 实时展示。

```bash
# 跑分析（Gate 用腾讯实时指数，板块资金流用东财，个股打分复用 golden-gated review 引擎）
stocknote tailpick --db /tmp/tailpick.db --out /tmp/tailpick.json --force
# 一天内重复跑会跳过写库（--force 覆盖）；大盘大跌时只出闸门、不产生信号
# 记录真实成交：signal_id 来自 tailpick-show 的第一列
stocknote tailpick-fill 1 buy 23.50 --shares 100 --date 2026-12-07 --db /tmp/tailpick.db
stocknote tailpick-fill 1 sell 24.20 --shares 100 --date 2026-12-08 --db /tmp/tailpick.db
# 次日卖出后看盈亏；--period=month|year|all 做月末/年终统计
stocknote tailpick-settle --db /tmp/tailpick.db      # 自动回填每个信号的次日结果（无需手填）
stocknote tailpick-show --db /tmp/tailpick.db --period=month
# 回测同一份策略：按历史日线逐日滚动，次日收盘卖出（含费）
stocknote tailpick-backtest --codes=600000,000001 --from=2026-01-01 --to=2026-12-31
# 补跑历史某天（14:30 任务失败后用）
stocknote tailpick --db /tmp/tailpick.db --date 2026-12-07 --out /tmp/tailpick.json --force

# 导出：CSV 供手工下单核对，或台账口径 JSON（人工确认后再并入公开台账）
stocknote tailpick-export --db /tmp/tailpick.db --format=csv --out /tmp/picks.csv
stocknote tailpick-export --db /tmp/tailpick.db --format=ledger --out /tmp/entries.json
# 把网页里填的成交价并进库（重复导入不会重复记账）
stocknote tailpick-import-fills --file 成交记录_2026-12-07.csv --db /tmp/tailpick.db
# 参数敏感性：一次只动一个阈值，看结论会不会翻
stocknote tailpick-backtest --codes=600600,600406,... --from=2026-01-01 --to=2026-12-05 --grid
# 数据库快照（VACUUM INTO，WAL 下唯一一致的拷贝方式）
stocknote backup --db /tmp/tailpick.db --out /tmp/tailpick-bak.db
# 14:55 复核价：14:30 的信号到真下单时可能已经跑了，先看漂移再决定追不追
stocknote tailpick-check --db /tmp/tailpick.db --out /tmp/tailpick-check.json
```

- 盈亏口径：**净收益 = (卖出/买入 - 1 - 双边万2.5佣金 - 卖出千1印花税) × 100%**；月末/年终按**卖出平仓日**归期。页面上统计直接来自本地 DB 的真实成交，不再写死为 0。`tailpick-show` 对未平仓信号用腾讯实时现价算浮盈，触及 -4% 止损价打 `STOP` 标记。
- 回测用**后复权**，实盘用前复权。前复权锚定最新价，每次除权都把整段历史重新缩放，同一个窗口 6 月跑和 12 月跑结果不同，你没法判断是策略变了还是数据变了；后复权锚定上市价，一根 K 线的数值一旦产生就永不改变。指标不受影响——两条序列只差一个常数比例，MA/RSI/ATR% 完全一致。K 线缓存也按复权方式分文件（`<code>.qfq.json` / `<code>.hfq.json`），否则一次实盘预热就会把前复权价塞进回测的缓存。
- 参数敏感性（`--grid`）：一次只动一个阈值（vol_ratio / rsi_low / rsi_high / atr_max），其余保持实盘值，看胜率和净收益会不会翻符号。**不做多参数网格寻优**——那是把过拟合包装成发现。判定规则很硬：一个参数只有在扫描区间内让结论翻符号才算「吃紧」，全程同号说明这个数字是安慰剂。
- 每日快照：`tailpick_settles` 只存在本地库，文件丢了记分板就没了。发布脚本每次运行先 `stocknote backup` 到 `data/backups/tailpick-YYYYMMDD.db`，保留最近 7 份。用 `VACUUM INTO` 而不是 `cp`——WAL 模式下直接拷文件可能拿到写了一半的页。
- 基本面排雷（`tailpick-blacklist`）：K 线看不出「今晚公告首亏」「明天解禁 30% 流通盘」这类事，但隔夜持有会实打实吃到。清单来自东财公开数据中心的两个报表（`RPT_PUBLIC_OP_NEWPREDICT` 业绩预告、`RPT_LIFT_STAGE` 限售解禁），**判定在 Rust 里做**：只认 `首亏/续亏`（硬排除）与 `预减/增亏`（只提示），业绩预告只取近 30 天内公告的（更早的已被price in），解禁取未来 7 天内且占比 ≥3% 流通盘的。为什么不走妙想那种自然语言取数：查「预亏」会连「减亏」（其实是改善）一起返回，语义不可靠；而这两个报表接口是本机可达的确定性 JSON。结果写 `out/blacklist.json`；`tailpick.json` 里带 `blacklisted` 字段，页面在选股表上方分两档列出「已排除」和「仅提示」的票与原因——不显示就等于暗箱操作。今天实测 26 只（全是解禁），当天候选池无命中。
- 复核价（14:55）：信号 14:30 生成、14:50-15:00 才下单，中间半小时的价差决定了「追不追」。`tailpick-check` 用最新价重报一次，`drift = (复核价 - 信号价)/信号价`，超过 **±1.5%** 标为 `chase`（已涨，追高风险大）或 `fade`（已跌，走弱可放弃），结果写 `out/tailpick-check.json`，页面在「复核价」列显示并标红。定时任务 `scripts/tailpick-publish.sh --check` 每交易日 14:55 跑；它只写这一个文件，不改信号、不改库。
- 行情源冗余：`qt.gtimg.cn` → `sqt.gtimg.cn` → `web.ifzq.gtimg.cn` 日线末两根，三条路径算出的指数涨跌逐位一致（`cargo test -p stocknote-tailpick live_index_feeds_respond -- --ignored` 可现场验证）。新浪 `hq.sinajs.cn` 与东财 `push2` 在本机一律 403/连接失败，所以冗余只做到端点级，没有厂商级。
- `tailpick-show` 会列出 `DUE SELL`：已买入但买入日早于今天、还没记卖出的信号（隔日超短提醒）。
- 闸门：主要指数任一 ≤ -2%，或全市场下跌占比 > 80%（宽度用东财全 A 单次 clist 计数，沪深北不重复；失败退回快照）→ 当日不交易。闸门 JSON 标 `index_source`/`breadth_source`（live/snapshot），任一项是快照则 `stale=true`，页面显示「非实时数据」。板块得分 = 涨幅×2 + 主力净流入(亿)×0.5 + 涨停数×3 + 近5日连续性×2；个股叠加涨停基因/低吸 RSI/量比加成，评分复用被 golden gate 逐字节验证的 `review::analyze`；**空 signals（仅靠 bonus 加分）不入选**，买入/证伪条件按实际命中策略生成。
- 成交纪律：每个信号带 -4% 止损价和 1 万元单位建议股数（整百股）；候选池放宽到 20 只、每板块最多 2 只且分差 >5 才取第二只、按代码全局去重；K 线并发抓取（4 线程，零依赖 `thread::scope`）。
- 数据源链（板块/成分）：**东财 → 新浪行业 → 本地快照**。新浪 `newSinaHy.php` 是**纯行业**分类，天然不会把「昨日连板_含一字」这类概念板块混进候选池；成分用 `Market_Center.getHQNodeData?node=new_xxx` 分页取。只有前两源都失败才落到本地 `boards.json` 并标 `degraded=true`。
- 口径诚实：新浪只公布**成交额**、没有净流入，所以 `Sector.flow_kind` 会标成 `turnover`，页面显示「成交 X 亿」而不是把成交额冒充净流入。
- 涨停池兜底：东财 `getTopicZTPool` 挂了时，用本地 `px.json` 逐码判断 `chg >= price_limit_pct(code) - 0.2`（主板 10%、创业板/科创 20%、北交所 30%），不会把北交所 +11% 误判成涨停。
- 停牌与除权：最后一根 K 线距分析日超过 10 个自然日 → 视为停牌跳过（陈旧窗口照样能算出「很确定」的分数）；相邻收盘价单日变动超过 30% → 视为除权跳空或数据错误，整只票跳过。
- 东财限流/休市：`scripts/tailpick-publish.sh` 用腾讯实时行情时间戳判断交易日，非交易日静默跳过。
- 网络工具：`scripts/curl` 是仓库内置的最小 curl（系统无 curl、`/tmp` 会被清理），无需外部依赖。
- 一键发布：`scripts/tailpick-publish.sh`（跑分析 + 把含真实统计/待卖提醒的 `tailpick.json` 推到 signal-data；flock 防并发、`json.tool` 校验、推送失败非零退出）。
- 页面新鲜度：fp.1211.cc.cd「尾盘选股」只在 JSON 日期=今天且 `updated≥14:30` 时展示为今日信号，否则提示「等待 14:30 发布」，不把旧文件当今日结果。
- 发布闸门（P0-3）：`date≠今天` / `stale=true` / `gate ok 但 0 picks` 三种情况拒绝推送并保留上一版，避免限流产出的空信号覆盖好数据。
- 闸门分层（P1-4）：上证/深证 -2.0%，创业板指/科创50 -3.0%，中证500/1000 -2.5%，北证50 -3.5%；按 `跌幅/阈值` 归一化取最差，避免高波动指数日常波动误关。
- 市场宽度（P1-1）：优先东财实时全A，失败改用本地 `px.json`（零网络），再退 `stats.json` 快照，来源写进 `breadth_source`。
- 止损与仓位（P1-2）：止损 = 收盘 − 2×ATR，夹在 -1%..-8%；股数 = min(账户 1% 风险预算 / 每股风险, 账户 20% 仓位上限)，取整百股。
- 总仓位上限：单票 20% 之外再加全组合 50% 上限（`MAX_TOTAL_EXPOSURE`），按评分从高到低吃预算，超出的削减到整百股、连 100 股都放不下就丢弃。三只票同时打满 20% 等于一天压 60% 仓位，这不是分散。
- 板块去重：同一行业只取一只。`industry_key()` 把「白酒Ⅱ / 白酒Ⅲ」这类分级后缀归一，避免同一行业占满 Top3。
- 板块来源与降级的关系：新浪行业在位时 `degraded=false`，照常发布；只有东财和新浪同时挂掉才降级，此时发布闸门拦下不发。
- 降级不发布：板块接口挂掉时 `degraded=true`，此时候选池来自本地 `boards.json`，里面概念板块（如「昨日连板_含一字」）和行业板块混在一起，选出来的其实是「昨天连板的票」。因此 `scripts/tailpick-publish.sh` 遇到 `degraded=true` 直接 SKIP 并保留上一版，页面也不展示选股表——宁可今天没信号，也不发次品。
- 次日结果自动回填（`tailpick-settle`）：每个信号记录「信号日之后第一根日线」的开高低收，用与回测一致的成本模型算 `pnl_pct` 存入 `tailpick_settles`。这样胜率不再依赖你有没有手工记成交，`tailpick-show` 会同时打印 `AUTO-STATS`（自动）和 `STATS`（手工）两行。
- 回测真实性（P1-3）：买入加 +0.1% 滑点、卖出减 0.1%；涨停（主板 10%/创业科创 20%/北交所 30%）买不进、跌停卖不出的样本计入 `skipped_unfillable` 并剔除。
- 分策略归因（P1-5）：回测输出 `by_strategy`，按 s1/s2/s3/s4 分别给胜率与盈亏因子。
- 标的过滤（P1-6）：**不做科创板（688/689）、北交所（43x/8xx/920）、ST/*ST/PT、退市整理期（名称含「退」）**。选股候选池、回测、涨停加分三处同时过滤；名称未知时只按代码过滤，不误杀。选股、回测、涨停加分三处同时过滤；闸门也不再参考科创50/北证50——不持有的标的，其暴跌不该关掉主板。
- 名称回填：板块成分接口降级时只拿得到代码，用 `names.json` 回填，避免发布出「代码无名」的信号。
- 成交价录入（两条路，字段一致）：网页版在选股表的「买入价 / 卖出价」两列直接填，回车即存 `localStorage`（只在本机，无账号）；终端用 `stocknote tailpick-fill <编号> <buy|sell> <价格> --shares N`，写入 `tailpick_fills` 表并参与 `tailpick-show` 的盈亏统计。
- 成交记录汇合（⑨）：网页「导出成交记录 CSV」后跑 `stocknote tailpick-import-fills --file 成交记录_YYYY-MM-DD.csv`，把浏览器里的成交价并进 SQLite。导入前先清该信号的旧记录再写，**重复导入不会重复记账**；库里没有的编号会跳过并逐条打印。这样网页是输入面、CLI 是账本，统计/回测/导出只有一个真相。
- K 线缓存（⑤）：日线按代码缓存在 `$STOCKNOTE_CACHE_DIR`（默认 `~/.cache/stocknote/klines`）。**收盘后**当天的 K 线不再变，同一交易日的缓存永久复用；**盘中**用 600 秒 TTL（`KLINE_CACHE_TTL_SECS`），既不会拿隔夜数据当实时，也不会在 14:30 重试时重拉 60 次。`STOCKNOTE_NO_CACHE=1` 可强制走网络。实测冷启 22s → 热启 7s。
- 失败告警（⑧）：每次发布——成功或被闸门拒绝——都会把 `out/health.json` 写进 signal-data（`status`/`stage`/`message`/`updated`）。页面的「今日信号未发布」提示会带上最近一次任务的执行时间与原因，因此「任务根本没跑」和「跑了但被拒」不再看起来一样。
- 代码结构（⑦）：`crates/tailpick/src/` 拆成 `net.rs`（curl / JSON / signal-data 双镜像 URL）、`kline.rs`（日线抓取 + 缓存 + 停牌除权判定）、`backtest.rs`（回测 / 成本模型 / 次日回填）、`lib.rs`（闸门 / 板块 / 选股 / 仓位）。对外 API 由 `lib.rs` 统一 `pub use`，调用方路径不变。

## 本地 Web 界面

```bash
# 在 127.0.0.1:8765 起本地 Web shell
stocknote serve --db /tmp/demo.db --port 8765
# 浏览器打开 http://127.0.0.1:8765
# 可选：加请求头 X-StockNote-Token 后，API 会校验该 token（多用户机器防本地误触）
```

页面包含：持仓/自选列表（现价、买点、条件位）、粘贴 CSV 直接跑复盘引擎、最近笔记列表；并支持新增股票、改/删笔记。

### Web API

| 方法 | 路径 | 说明 | body |
|---|---|---|---|
| GET | `/` `/index.html` | 自包含页面 | — |
| GET | `/api/stocks` | 股票列表（现价/三条件/买点/持仓） | — |
| POST | `/api/stocks` | 新增股票 | `{"code","name","market_type","current_price",...}` |
| GET | `/api/notes` | 最近 50 条笔记 | — |
| PUT | `/api/notes` | 改笔记 | `{"id","title","content"}` |
| DELETE | `/api/notes?id=N` | 删笔记（也接受 `{"id":N}` body） | — |
| POST | `/api/review` | 跑复盘引擎，返回 Markdown 报告 | 日线 CSV 文本 |
| GET | `/api/health` | 健康检查 | — |

所有 `/api/*` 在设置 token 后需带 `X-StockNote-Token` 头。

## 数据库 schema（v15，10 表 + tailpick 3 表）

`tailpick_signals`（date+code 唯一，信号/闸门/止损规则/status）、`tailpick_fills`（signal_id→side/price/shares/date）与 `tailpick_settles`（signal_id 主键 → settle_date/open/high/low/close/pnl_pct）独立追加，不影响 stock_notes 老库兼容。

| 表 | 主键 | 关键字段 |
|---|---|---|
| `stock_items` | id | code/name/market_type、三维买卖计划 `p_*`、记录 `r_*`、条件位 `c_*`(bitmask) |
| `note_items` | id | title、content(Quill Delta JSON) |
| `stock_item_tags` / `stock_tags` | id | 股票标签 + sortOrder |
| `note_item_tags` / `note_tags` | id | 笔记标签 + sortOrder |
| `stock_trades` | id | stock_id、price/shares(TEXT)、trade/close_date、开平仓字段 |
| `message_items` | id | 条件触发消息 |
| `note_assets` | id | 笔记内资产记录 |
| `daily_bars` | code+date | 全市场日线仓库（来自通达信盘后包） |
| `fund_flow` | code+date | 主力净流入（元）、换手率（%，缺数据为 NULL） |

约束：所有原本 TEXT 的价格/市值/PE/PB 字段保持 `Option<String>`（不转 f64，避免读老库时数值漂移）；bool 为 INTEGER 0/1；DateTime 为 INTEGER ms 或 DATETIME 文本。`ensure_schema()` 每次打开都跑 `IF NOT EXISTS`，可安全补齐老库缺的表；`user_version` 升至 14。

## 测试覆盖

- `db`：schema 幂等、股票增删改查、DATETIME 文本解析（非 1970）、批量改价事务原子性、笔记/交易往返、条件位与 Dart 一致。
- `quote`：代码前缀、A/HK 字段映射、GBK 解码、URL 拼接、TTL 缓存命中。
- `signal`：JSON 解析（px/tags/ledger/indices）、现价差异/事务应用、台账与量化标签转笔记。
- `web`：页面/健康/404、股票/笔记读写、复盘引擎端到端。
- `cli`：参数解析（db_path/signal_opts/need）、未知命令报错、help 干净退出。
- `review`：13 组 golden 行为门禁（逐字节）。
- `tailpick`：大盘闸门（大跌/宽度/正常 + 分层阈值）、板块排序（东财/新浪双源）、两种 K 线形状解析、停牌与除权过滤、盈亏统计、ATR 止损与风险预算仓位、总仓位上限、行业去重、次日结果回填、回测成交过滤与分策略归因、导出 CSV/台账 JSON。
- `db`：schema 幂等迁移、老库 v8 兼容、事务化批量改价、WAL + busy_timeout（web/定时任务/CLI 并发写不锁死）、成交合法性校验。
- `web`：本地 HTTP 壳（读超时 30s、API token、写接口、XSS 安全渲染）。
- `wasm`：浏览器引擎，报告日期从数据推导，缺省不再回退固定常量。
- `tdx`：盘后包解析（.cod 名称 + .md1 数值，小端 f64）、按市场过滤代码、截断下限、404 视为非交易日。
- `flow`：东财/新浪两种资金流载荷解析、secid 分市场、流通股本从市值/现价推导、换手率取第 61 字段。

合计 **116 个测试**（`cargo test --workspace`）。

## 路线

- [x] 无头核心：db / quote / review / condition / import / CLI
- [x] Signal 数据源接入（signal-fetch / signal-px / signal-tags / signal-ledger / signal-show）
- [x] 本地 Web shell（stocknote serve，std::net 零新依赖，读写 API + token）
- [x] 健壮性 hardening（P0/P1：幂等 schema、事务、错误传播、畸形输入防 panic）
- [x] 测试补齐（db/cli/web/quote/signal + golden gate）
- [x] 尾盘选股 tailpick（闸门/Top3 板块/Top3 个股/手动成交/月末年终统计 + fp 展示 Tab）
- [x] 行情 HTTP 拉取（CLI `quote` 子命令，curl 子进程 + GBK 解码 + TTL 缓存）
- [ ] Tauri 2 桌面壳（可选；当前 Web shell 已覆盖主要浏览场景）

## 回测说了什么（2026-12-07 实测，12 只样本，2026 全年）

```
908 笔 · 胜率 35.5% · 净 -0.40%/笔
vol_ratio  0.9→1.5  : -0.40% ~ -0.42%   （成交 908→816）
rsi_low    20→40    : -0.40% ~ -0.40%
rsi_high   65→75    : -0.37% ~ -0.40%
atr_max    3.5→8.0  : -0.39% ~ -0.40%
```

单边成本约 0.35%（佣金 0.025%×2 + 印花税 0.1% + 滑点 0.1%×2），也就是说**毛边际约等于零，净收益是负的**，而四个阈值无论怎么调都在 -0.4% 附近晃——这不是参数没调好，是这套 s1/s2/s4 组合本身没有可提取的边际。

结论记录在这里，而不是靠调参把它藏起来。要动的话，方向是换信号（而不是换阈值），或者把持有期从「次日卖出」拉长再验证。

## 换信号之后（Signal 管线的量化标签，2026 全年，200 只样本）

既然「换信号」是方向，就把管线里那 8 个量化标签按同样的走法跑了一遍。8 个里只有 5 个能从日线重算（放量上攻 / 一年新高 / 近月强势 / 阶段回调 / 地量）；主力大买、资金流出要分时资金流，高换手要流通股本，日线里没有，就**不造代理指标**，直接标为不可回测。

```
hold=5 天   基线 -0.73%/笔
  阶段回调  2030 笔  49.1%  +0.393%   edge +1.13pp
  地量      3739 笔  44.2%  -0.355%   edge +0.38pp
  近月强势  2326 笔  39.4%  -1.603%   edge -0.87pp
  放量上攻   985 笔  36.2%  -1.705%   edge -0.97pp
  一年新高   719 笔  36.7%  -2.028%   edge -1.30pp
```

看上去「阶段回调」是唯一有正收益的。但把它按前后两半切开：

```
阶段回调   前半 -2.246%(551 笔)   后半 +1.383%(1497 笔)   ← 符号翻转
地量       前半 -0.146%(2030 笔)  后半 -0.605%(1714 笔)   一致（都为负）
```

**全期 +0.39% 是两段相反行情的平均**：上半年抄底越抄越深，下半年反弹才赚钱。这种数字不能拿去下单——它测的是 regime，不是信号。`tailpick-tags --split` 就是为这件事留的闸门：全期均值为正但两半符号相反的标签，一律不算发现。

另外三个动量类标签（放量上攻 / 近月强势 / 一年新高）在任何持有期、任何一半样本里都是负的，而且是**越拿越亏**（hold=10 时 -2.3% / -2.7% / -3.6%）。买动量票次日就卖，在 A 股是稳定亏钱的。

这三条都写在这里，不是为了自证勤奋，是为了下次有人想「调一调再试试」时，先看到已经试过了。

### 换一批股票再验一次

上面那 200 只是按代码顺序截的，全落在 000/001/002 段（深主板），样本本身有偏。所以又按等距抽样取了 150 只，横跨 000/002/300/600/601/603/605 六个板块段重跑：

```
hold=5 天   基线 -0.68%/笔
  阶段回调  2032 笔  +1.153%  edge +1.84pp
  一年新高   692 笔  +0.429%  edge +1.11pp
  近月强势  2324 笔  -0.471%  edge +0.21pp
  地量      2819 笔  -0.603%  edge +0.08pp
  放量上攻   835 笔  -1.196%  edge -0.51pp

分半检验（hold=5）
  近月强势  前半 +1.370%  后半 -4.960%   翻转
  一年新高  前半 +1.046%  后半 -4.408%   翻转
  阶段回调  前半 -1.463%  后半 +1.679%   翻转
  地量      前半 -0.175%  后半 -1.051%   一致（都为负）
  放量上攻  前半 -0.282%  后半 -2.402%   一致（都为负）
```

换一批股票，**五个标签没有一个通过**：三个是 regime 翻转（换个半年就反号），两个是稳定为负。阶段回调在上一批里是 -2.25%/+1.38%，这一批是 -1.46%/+1.68%——翻转方向一致，说明它真的是「上半年抄底吃亏、下半年抄底赚钱」，而不是哪批股票的偶然。

一年新高更值得记一笔：在上一批里它两半都为负，在这一批里却是 +1.05%/-4.41%。同一个标签在不同样本里连符号都不同，这比"负收益"更能说明它测的是行情不是信号。

结论：**这套管线里的 8 个标签，没有一个是可以直接拿去下单的信号。** 这不是坏消息——知道它不能，比拿它下单亏钱好。

## 持有期：次日卖出是最差的选择（2026-12-07 实测）

选股器一直「次日卖出」，这个规则从来没被验证过——它只是尾盘策略的默认假设。把信号固定、只移动出场日，答案很直接（60 只等距样本，2026 全年）：

```
hold=1   天  s4 +0.051%   s1 -0.486%   s2 -0.577%   s3 -0.678%
hold=5   天  s4 +1.285%   s1 -0.393%   s2 -0.840%   s3 -0.611%
hold=10  天  s4 +1.425%   s3 +0.393%   s1 +0.115%   s2 -0.243%
```

次日卖出对**每一个**策略都是最差或接近最差的持有期。这不是参数问题，是规则本身选错了。

## 但没有一个策略跨得过两个半年（150 只等距样本，分半）

```
2026 上半年                              2026 下半年
hold=10  s3 放量突破  +3.396% (edge +4.52)   s4 超跌反弹  hold=5  +2.405% (edge +3.20)
         s1 多头排列  +2.502% (edge +3.63)   s4 超跌反弹  hold=10 +1.982% (edge +3.87)
         s4 超跌反弹  -1.064%                s3 放量突破  -0.798% / -0.300%
         s2 回踩MA20  -1.135%                s1 多头排列  -1.179% / -0.951%
```

**动量（s1/s3）和反转（s4）是互斥的 regime 赌注**：上半年动量赚、反转不赚；下半年反过来。没有一个策略在两半都为正。

这也解释了为什么「找一个好参数」永远找不到——参数在换，regime 在换，而回测把它们平均成了一个看起来平庸的数字。

## 所以页面上加了「策略温度」

既然问题不是「哪个策略最好」而是「最近哪一类在起作用」，`stocknote tailpick-heat --lookback=20 --hold=5` 就在每天 14:30 顺手算一次各策略近 20 个交易日的表现，写进 `tailpick.json` 的 `heat` 字段，页面用紫色条显示：

```
策略温度（近 20 个交易日，持有 5 天）
超跌反弹 +4.63%　|　回踩MA20 +0.83%　|　多头排列 -1.23%　|　放量突破 -3.09%
→ 近 20 日反转类占优
```

页面上写死了那句话：**这是说明最近哪类在起作用，不代表接下来还是它。** 把它当预测用，就变成了又一个没有边际的信号。

一个策略亏钱不可怕，可怕的是不知道它为什么亏。现在至少知道：s1/s3 在 2026 下半年亏，是因为那半年是反转行情，不是因为它坏了。

## 出场规则改成「按策略持有 N 个交易日」

次日卖出是惯例，不是结论。实测（60 只等距样本、全年）次日卖出对每个策略都是最差或接近最差的持有期，所以规则改成按策略持有：

| 策略 | 持有 | 依据 |
|---|---|---|
| s4 超跌反弹 | 5 个交易日 | hold=5 胜率最高（55.4%），hold=10 收益略高但回撤更大 |
| s1/s2/s3 | 10 个交易日 | 趋势/突破需要时间，hold=1 全是负的 |

到期日按**交易日**算，不是自然日：`stocknote tailpick-show` 里每条持仓显示 `hold=N/M天 due=YYYY-MM-DD`，节假日不会提前触发。`session_after` / `sessions_between` 都读指数日历，春节那种十几天的空档只算一个交易日。

止损优先于持有期：`STOP<=` 的持仓先处理止损，不用等到期。

## 总开关：一行命令停掉发布

```bash
stocknote tailpick-halt --reason="回测不支持继续发信号"   # 立刻停
stocknote tailpick-resume                                # 恢复
```

写一个 `data/HALT.json`（路径可用 `$TAILPICK_HALT` 覆盖）。发布脚本在**跑分析之前**就检查它，命中就只上报 `health.json` 的 `status=halted` 然后退出——不会覆盖已有信号，也不会跑一半。

HALT 文件损坏时仍然算停：读不出来的停车标志也是停车标志，不是绿灯。

页面会读 `health.json`，显示「已手动暂停发布：<原因>」。


## 全市场日线仓库：把「150 只样本」换成「全部 5400 只」

在此之前，每一个回测都只跑 150 只票，因为拿日线要一只一只发 HTTP 请求，5400 只跑不动。这个抽样偏差一直挂在所有结论上：**你测的是「我抽到的这 150 只」，不是「A 股」。**

通达信官网的盘后包把这件事一次解决：每个交易日一个 ZIP（约 2.7 MB），装的是沪深北**全部证券**当天的日线。

```
stocknote tdx-sync --db data/tailpick.db --from 2026-06-01 --to 2026-12-04
stocknote tdx-stats --db data/tailpick.db
stocknote tailpick-tags --warehouse --from 2026-09-01 --to 2026-12-04 --hold 5,10
```

- 一天一个包，非交易日官网直接 404，所以**不需要维护节假日表**：`tdx-sync` 逐日拉，404 就跳过，已入库的日期默认跳过（`--force` 重拉）。
- 包内是 `shYYMMDD.cod`（150 字节/条：代码、行情块序号、GBK 名称）+ `shYYMMDD.md1`（512 字节/块：昨收@4、开@12、高@20、低@28、收@36、成交量@56（u64，单位**股**）、成交额@72（元）），全部小端。北交所文件从 2022-05-06 起才有。
- **代码必须按市场过滤**：`000001` 在沪市文件里是上证指数，在深市文件里是平安银行。不按市场过滤就会把指数价写进股票行（这个 bug 真的发生过，`is_a_share_in(market, code)` 就是为此存在）。
- 只存 A 股（沪 600/601/603/605/688/689、深 000/001/002/003/300/301、京 920/43x/83x/87x），债券、ETF、指数一律丢弃；但**截断检查用的是「全部有价记录数」**（沪 ≥10000、深 ≥3000、京 ≥50），因为这是文件完整性的证据，和存不存无关。
- 成交量单位是「股」，腾讯 K 线是「手」（科创板除外），两套数据**不能混在同一条序列里**算量比。


## 全市场重跑：4590 只票，不是 150 只（2026-09-01 ~ 12-04）

仓库建好之后，同一套标签检验第一次跑在**全市场**上（127 个交易日的盘后包，4590 只票满足 ≥80 根日线）：

| 标签 | hold=5 笔数 | hold=5 均值 | 相对基线 | hold=10 均值 | 相对基线 |
|---|---|---|---|---|---|
| 阶段回调 | 20,641 | **+0.109%** | **+1.469pp** | -3.771% | -0.977pp |
| 地量 | 24,198 | -1.662% | -0.302pp | -2.839% | -0.044pp |
| 放量上攻 | 6,856 | -2.074% | -0.714pp | -4.105% | -1.310pp |
| 一年新高 | 6,436 | -2.568% | -1.208pp | -4.475% | -1.680pp |
| 近月强势 | 11,267 | -3.028% | -1.668pp | -4.010% | -1.215pp |

**先看基线**：同期「随便哪天买、持 5 天」是 **-1.360%/笔**，持 10 天是 **-2.795%/笔**。这三个月是单边下跌，所以表里几乎每个数都是负的——**能说明问题的只有「相对基线」那一列**，它衡量的是「这个标签比随便买强多少」，已经把大盘涨跌扣掉了。

结论：

- 唯一在绝对收益和相对基线都为正的是**阶段回调 + hold=5**（+0.109%，比基线强 1.47pp）。这符合直觉：全市场在跌的时候，跌透了反弹的票确实比平均水平好。
- 其余 4 个标签（地量、放量上攻、一年新高、近月强势）在两个持有期都跑输基线。**动量类标签在这三个月是反指。**
- **但阶段回调仍然过不了分半检验**：前半 -1.881%（8,237 笔）／后半 +1.431%（12,404 笔），**符号翻转**。这已经是第三个独立样本给出同样的翻转（150 只样本 -2.25/+1.38，另一批 -1.46/+1.68）。三次都翻、方向一致，说明它是**行情状态的赌注**，不是稳定的边际。
- 于是全市场这一轮把 5 个标签全部否掉。这不是数据不够——20,641 笔已经很多了；是**这些标签本身没有跨状态的可提取收益**。

复现：

```
stocknote tdx-sync --db data/tailpick.db --from 2026-06-01 --to 2026-12-04
stocknote tailpick-tags --db data/tailpick.db --warehouse --from 2026-09-01 --to 2026-12-04 --hold 5,10
stocknote tailpick-tags --db data/tailpick.db --warehouse --from 2026-09-01 --to 2026-12-04 --hold 5 --split
```

一轮全市场检验在 release 构建下约 10 分钟（SQLite 里 70 万行、4590 条序列）。

## 三个「日线里没有」的标签，补上数据之后（2026-09-01 ~ 12-04，4590 只）

Signal 管线有 8 个量化标签，其中 5 个能从日线重算，另外 3 个此前**一个数字都没有**——因为日线里没有资金流，也没有流通股本：

| 标签 | 定义 | 缺什么 |
|---|---|---|
| 主力大买 | 当日主力净流入 ≥ 5000 万元 | 分档资金流 |
| 资金流出 | 当日主力净流出超过 5000 万元 | 分档资金流 |
| 高换手 | 当日换手率超过 20% | 流通股本 |

补数据的方式（`stocknote flow-sync`）：

- **主力净流入**取东财 `push2his .../fflow/daykline`，备用新浪 `MoneyFlow.ssl_qsfx_zjlrqs`。两个源都要，因为东财的 push2 系主机对大陆住宅 IP 会间歇性 `HTTP 000`——这不是代码问题，是它不给你。
- **换手率 = 当日成交量 / 流通股本**。东财那条带历史换手率的 kline 端点正好是被拒的那个，所以换手率是**算出来的**：成交量来自本地日线仓库（股），流通股本取腾讯行情快照的 `流通市值 / 现价`。快照会随送转/解禁漂移，所以只在短窗口用。
- 结果：**4590 只 × 150 天 = 687,921 行**，零失败。

### 同一天的钱（收盘后视角，lag 0）

基线：hold=5 **-1.360%/笔**，hold=10 **-2.795%/笔**。

| 标签 | hold=5 笔数 | hold=5 均值 | 相对基线 | hold=10 均值 | 相对基线 |
|---|---|---|---|---|---|
| 主力大买 | 21,997 | -1.780% | -0.419pp | -4.508% | -1.713pp |
| 资金流出 | 18,153 | -2.803% | **-1.443pp** | -4.470% | **-1.675pp** |
| 高换手 | 2,587 | -4.684% | **-3.324pp** | -8.147% | **-5.352pp** |

### 昨天买、今天看（14:30 真正知道的信息，lag 1）

用**前一天**的资金流给今天打标签——这才是 14:30 做决定时手上有的东西：

| 标签 | hold=5 均值 | 相对基线 | hold=10 均值 | 相对基线 | 分半（hold=5） |
|---|---|---|---|---|---|
| 主力大买 | -2.248% | -0.888pp | -4.785% | -1.990pp | -2.400 / -2.116 一致 |
| 资金流出 | -2.435% | -1.075pp | -3.936% | -1.141pp | -2.504 / -2.365 一致 |
| 高换手 | -4.407% | **-3.047pp** | -7.466% | **-4.671pp** | -4.727 / -4.172 一致 |

### 结论：三个都不能当买入信号，但两个可以当「别买」的过滤器

- **作为买入信号，三个全部失败**：没有一个在绝对收益或相对基线上为正，lag 0 和 lag 1 都一样。这批标签到此为止，8 个标签全部检验完毕，**没有一个是正边际**。
- **但它们是稳定的反向指标**：分半之后三个标签在两半里**符号一致、量级接近**（不像「阶段回调」那样翻转）。高换手昨天超过 20% 的票，未来 5 天比随便买差 3.0pp、10 天差 4.7pp——这个差距在 2,500 笔样本上稳定，两半分别是 -4.7 / -4.2。
- 换句话说：**「换手率爆掉」和「主力大额流出」不是买点，是避开点**。这和直觉一致（追高换手 = 接盘），但之前只是直觉，现在有 2 万笔数据。
- 还没做的一步：把这个否决条件接进选股器本身（`pick_stocks`），量一下「加了否决之后，原来的 3 只票会变成什么」。这需要把资金流接进 `run_backtest` 的候选循环，属于产品改动，单独做。

复现：

```
stocknote flow-sync --db data/tailpick.db --days=150        # 约 80 分钟，可中断续跑
stocknote tailpick-tags --db data/tailpick.db --warehouse --flow --from=2026-09-01 --to=2026-12-04 --hold=5,10 --split
stocknote tailpick-tags --db data/tailpick.db --warehouse --flow --flow-lag=1 --from=2026-09-01 --to=2026-12-04 --hold=5,10 --split
```

一轮全市场资金流检验在 release 构建下 **4 秒**（数据在 SQLite 里）。

## 策略温度是上下文，不是过滤器（已回测证伪）

页面上那条「近 20 日哪类在起作用」是描述，不是建议。这个说法本身也该被检验，所以加了 `tailpick-regime`：逐日只用**已经实现**的收益（trailing 窗口，不含当天）挑出领先的那一类，然后只吃这一类的信号，和「所有信号都吃」比。

150 只等距样本、2026 全年：

| 持有 | 回看 | 无条件 | 跟温度 | 差 |
|---|---|---|---|---|
| 5 日 | 20 日 | +0.120%（7244 笔，胜率 44.7%） | −0.626%（1001 笔，胜率 38.6%） | **−0.75pp** |
| 5 日 | 40 日 | +0.120% | −0.360%（1123 笔，39.6%） | −0.48pp |
| 5 日 | 10 日 | +0.120% | −0.060%（866 笔，42.4%） | −0.18pp |
| 10 日 | 20 日 | +0.252%（6530 笔，43.1%） | −0.561%（1198 笔，38.6%） | −0.81pp |

回看 10/20/40、持有 5/10 全试过，**没有一个组合是正的**。原因是同一个：等一类策略「看起来在赚」的时候，往往正是它这一段行情要走完的时候，追上去刚好接在反转前。

所以：
- 温度条留着，用来解释「为什么今天没信号」或「为什么最近信号少」，**不用来决定只做哪一类**；
- 页面上写死了这个结论，免得以后自己或别人把它当择时信号用。
