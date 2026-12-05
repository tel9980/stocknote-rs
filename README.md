# stocknote-rs

全 Rust 版股票笔记内核：把 Flutter 版 `stock_notes` 的数据结构（Drift v14）、行情协议、买卖条件判定逐字搬到 Rust，并复用通过录制-重放门禁的复盘引擎。

## 状态

- 工作区：`model / db / quote / review / condition / import` 六个 crate + `stocknote` CLI。
- 复盘引擎通过 **13 组 golden 行为逐字节门禁**（来自 astock-review-kit）。
- SQLite 层兼容 `stocknotes_*.db`（v14 schema，TEXT 字段原样保留）。
- 行情层是 `qs_api.dart` 的纯 Rust 端口（GBK 解码、代码前缀、A/HK/US 字段映射）。
- 条件判定 = Dart `ConditionStatus` bitmask 与 `_setVarCondition` 的精确端口。

## 本地构建

```bash
cargo test --workspace
cargo build --release -p stocknote-cli
./target/release/stocknote init --db /tmp/demo.db
./target/release/stocknote list --db /tmp/demo.db
./target/release/stocknote review tests/sample.csv
```

`cargo test` 中的 `stocknote-review::gate` 会重放 `golden/recordings.json`，任何行为漂移都会让测试失败（rust-anything gate 语义）。

## 路线

- [x] 无头核心：db / quote / review / condition / import / CLI
- [ ] Tauri 2 GUI shell（复用现有 WebView HTML 页）
- [ ] 行情 HTTP 拉取（当前 CLI 只生成 URL 与解析给定文件）
