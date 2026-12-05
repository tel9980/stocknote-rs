# stocknote-rs 快速上手

## 0. 一键装好（本机已完成）

CLI 已装到 PATH，直接敲 `stocknote`。换机器时：

```bash
cargo install --path . --root /usr/local   # 或 cargo build --release -p stocknote-cli 后自行软链
```

## 1. 最常用：看实时行情

```bash
stocknote quote 600000 000001 00700
# 一行一个 JSON：现价 / PE / PB / 市值（A股、港股、美股都支持）
```

## 2. 跑复盘（不用建库，纯算）

```bash
stocknote review tests/sample.csv        # 输出 Markdown 复盘报告
```

浏览器版（打开即用，自动载入样例，数据不出浏览器）：
**https://stocknote-review-demo.pages.dev/**
- 打开 → 点「运行复盘」即可看效果
- `Ctrl+Enter` 快速运行
- 「下载样例CSV」拿到模板，改自己的数据再粘回去
- 「复制报告」直接带走 Markdown

## 3. 带数据库（本机私有 .db）

```bash
stocknote init --db /tmp/demo.db                    # 建库（兼容 stocknotes_*.db v14）
stocknote note tests/sample.csv --db /tmp/demo.db   # 复盘报告写成一条笔记
stocknote list --db /tmp/demo.db                    # 看持仓与买卖条件
stocknote serve --db /tmp/demo.db                   # 本地网页 http://127.0.0.1:8765
```

## 4. 接入你自己的 Signal 数据（tel9980/signal-data）

```bash
stocknote signal-fetch --dir /tmp/sig-cache                          # 拉全市场快照
stocknote signal-px --dir /tmp/sig-cache --db /tmp/demo.db --dry-run  # 先看差异
stocknote signal-px --dir /tmp/sig-cache --db /tmp/demo.db           # 确认后写回现价
stocknote signal-ledger --dir /tmp/sig-cache --db /tmp/demo.db       # 台账写成笔记
```

## 小抄

| 我想… | 命令 |
|---|---|
| 看行情 | `stocknote quote 代码...` |
| 跑复盘 | `stocknote review 文件.csv` |
| 网页看 | `stocknote serve --db ...` 或上面的 Pages 链接 |
| 更新现价 | `signal-fetch` → `signal-px --dry-run` → `signal-px` |
