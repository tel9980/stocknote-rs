#!/usr/bin/env bash
# 尾盘选股 14:30 定时任务：跑分析 → 生成 tailpick.json → 推送到 signal-data。
# 由 DSH schedule 在每个交易日 14:30 触发；幂等，同日重跑更新 tailpick.json。
set -euo pipefail

export PATH=/root/.cargo/bin:/tmp/bin:/root/.dsh/bin:$PATH
export CARGO_HOME=/root/.cargo RUSTUP_HOME=/root/.rustup CARGO_TARGET_DIR=/root/.cargo/target
export GH_TOKEN="$(grep -oP '(?<=^GITHUB_TOKEN=).*' /root/.dsh/.env | head -1)"

ROOT=/workspace/stocknote-rs
DATA=/tmp/signal-data-tailpick
DB="${TAILPICK_DB:-/workspace/stocknote-rs/data/tailpick.db}"

mkdir -p "$(dirname "$DB")"

# 1) 跑分析，产出 JSON（信号落到本地 DB，供 tailpick-show/tailpick-fill 统计）
cd "$ROOT"
cargo run -q -p stocknote-cli -- tailpick --db "$DB" --out /tmp/tailpick.json --force

# 2) 推送到 signal-data 的 out/tailpick.json（浅克隆，只改这一个文件）
rm -rf "$DATA"
git clone --depth 1 -q https://github.com/tel9980/signal-data.git "$DATA"
cp /tmp/tailpick.json "$DATA/out/tailpick.json"
cd "$DATA"
git config user.name  "tailpick-bot"
git config user.email "tailpick-bot@users.noreply.github.com"
if ! git diff --quiet -- out/tailpick.json; then
  git add out/tailpick.json
  git commit -q -m "chore: 尾盘选股信号 $(date +%F\ %H:%M)"
  git push -q origin main
  echo "OK: tailpick.json pushed to signal-data"
else
  echo "OK: tailpick.json unchanged, skip push"
fi
