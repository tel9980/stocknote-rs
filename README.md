# stocknote-rs

全 Rust 版股票笔记内核：把 Flutter 版 `stock_notes` 的数据结构（Drift v14）、行情协议、买卖条件判定逐字搬到 Rust，并复用通过录制-重放门禁的复盘引擎。

## 状态

- 工作区：`model / db / quote / review / condition / import / signal / web` 八个 crate + `stocknote` CLI。
- Web shell：`stocknote serve` 起一个本地（127.0.0.1）HTTP 服务，零新依赖（std::net 手写 HTTP/1.1），提供股票列表/笔记/复盘引擎 API 与一个自包含页面。
- 复盘引擎通过 **13 组 golden 行为逐字节门禁**（来自 astock-review-kit）。
- SQLite 层兼容 `stocknotes_*.db`（v14 schema，TEXT 字段原样保留；DateTime 兼容 INTEGER ms 与 DATETIME 文本）。
- 行情层是 `qs_api.dart` 的纯 Rust 端口（GBK 解码、代码前缀、A/HK/US 字段映射），`stocknote quote 600000 00700` 通过 curl 拉实时数据。
- 条件判定 = Dart `ConditionStatus` bitmask 与 `_setVarCondition` 的精确端口。
- Signal 数据源：从你自己的 `tel9980/signal-data` 拉静态 JSON（现价、标签、台账、指数），可把现价批量写回 DB 并把台账生成 Quill 笔记。

## 本地构建

```bash
cargo test --workspace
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

# 把 px.json 里的现价批量写回 DB（仅更新 current_price，保留市值/PE/ PB，重算三条件）
stocknote signal-px --dir /tmp/sig-cache --db /tmp/demo.db --near 0.03

# 先看差异、不写库（列出每只票 old->new 现价与条件位变化）
stocknote signal-px --dir /tmp/sig-cache --db /tmp/demo.db --dry-run

# 把 ledger.json 的研判台账写成一条 Quill 笔记
stocknote signal-ledger --dir /tmp/sig-cache --db /tmp/demo.db

# 预览任意缓存 JSON
stocknote signal-show ledger.json --dir /tmp/sig-cache --limit 30
```

## 本地 Web 界面

```bash
# 在 127.0.0.1:8765 起本地 Web shell（只监听本机，无鉴权即是本机可信）
stocknote serve --db /tmp/demo.db --port 8765
# 浏览器打开 http://127.0.0.1:8765
```

页面包含：持仓/自选列表（现价、买点、条件位）、粘贴 CSV 直接跑复盘引擎、最近笔记列表。API：`GET /api/stocks`、`GET /api/notes`、`POST /api/review`（body 为 CSV）、`GET /api/health`。

## 路线

- [x] 无头核心：db / quote / review / condition / import / CLI
- [x] Signal 数据源接入（signal-fetch / signal-px / signal-ledger / signal-show）
- [x] 本地 Web shell（stocknote serve，std::net 零新依赖）
- [ ] Tauri 2 桌面壳（可选；当前 Web shell 已覆盖主要浏览场景）
- [x] 行情 HTTP 拉取（CLI `quote` 子命令，curl 子进程 + GBK 解码）
