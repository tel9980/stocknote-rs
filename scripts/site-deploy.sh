#!/usr/bin/env bash
# 一条命令：检查 → 部署 → 回读。站点是纯静态 HTML，没有构建步骤，所以这里的
# 「构建」只剩两道守卫：页面脚本还能跑（page-smoke），以及没有把浅色块又写回
# 深色主题（配色回归检查）。
#
# 用法：bash scripts/site-deploy.sh [--dry-run]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
SITE="$ROOT/demo/site"
PROJECT="stocknote-review-demo"
DOMAIN="https://fp.1211.cc.cd/"
DRY=0
[ "${1:-}" = "--dry-run" ] && DRY=1

export PATH=/root/.cargo/bin:/root/.dsh/bin:$PATH
CLOUDFLARE_API_TOKEN="$(grep -oP '(?<=^CLOUDFLARE_API_TOKEN=).*' /root/.dsh/.env | head -1 || true)"
CLOUDFLARE_ACCOUNT_ID="$(grep -oP '(?<=^CLOUDFLARE_ACCOUNT_ID=).*' /root/.dsh/.env | head -1 || true)"
export CLOUDFLARE_API_TOKEN CLOUDFLARE_ACCOUNT_ID

echo "== 1/3 页面自检（demo/page-smoke.js）"
if command -v node >/dev/null 2>&1; then
  node demo/page-smoke.js
else
  echo "SKIP: 没有 node，跳过页面自检"
fi

echo "== 2/3 配色回归检查"
python3 - "$SITE/index.html" <<'CONTRAST'
import re, sys
html = open(sys.argv[1], encoding='utf-8').read()
bad = []

def lum(hexs):
    h = hexs.lstrip('#')
    if len(h) == 3:
        h = ''.join(c * 2 for c in h)
    r, g, b = (int(h[i:i + 2], 16) / 255 for i in (0, 2, 4))
    f = lambda c: c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4
    return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b)

# 页面是深色主题：任何浅色背景块都会让继承来的浅色文字消失。
for m in re.finditer(r'background:(#[0-9a-fA-F]{3,6})', html):
    if lum(m.group(1)) > 0.5:
        bad.append(m.group(1))
if bad:
    print('FAIL: 深色主题里出现浅色背景 %s' % sorted(set(bad)))
    raise SystemExit(1)
# #a60 在 #0f1115 上只有 2.5:1，已经换成 --warn。
if '#a60' in html:
    print('FAIL: 仍在使用 #a60（对比度不足）')
    raise SystemExit(1)
print('ok: 无浅色背景块、无 #a60')
CONTRAST

if [ "$DRY" = "1" ]; then
  echo "== dry-run：不部署"
  exit 0
fi

echo "== 3/3 部署到 Cloudflare Pages（$PROJECT）"
WRANGLER="$(ls -d /root/.npm/_npx/*/node_modules/.bin/wrangler 2>/dev/null | head -1 || true)"
if [ -z "$WRANGLER" ]; then
  echo "npx wrangler 缓存里没有，改用 npx -y wrangler@3" >&2
  WRANGLER="npx -y wrangler@3"
fi
$WRANGLER pages deploy "$SITE" \
  --project-name "$PROJECT" \
  --commit-dirty=true \
  --branch main 2>&1 | tail -12

echo "== 回读"
"$ROOT/scripts/curl" -fsSL --max-time 20 "$DOMAIN" -o /tmp/site-after.html
if grep -q -- '--warn' /tmp/site-after.html; then
  echo "OK: 线上已是新版本（$DOMAIN）"
else
  echo "NOTE: 线上还是旧版本，边缘缓存或部署延迟，稍后重试刷新" >&2
fi
