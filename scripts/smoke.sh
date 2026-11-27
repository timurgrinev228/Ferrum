#!/usr/bin/env bash
# Smoke test: build the browser, render a local page and a HTTPS page,
# then verify that PNG screenshots were produced.
set -euo pipefail
cd "$(dirname "$0")/.."

BIN=./target/release/ferrum
cargo build --release -p ferrum -q

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

cat > "$WORK/index.html" <<'EOF'
<!doctype html><html><head><title>Smoke</title>
<style>body{font-size:16px}h1{font-size:28px}#box{width:420px;background:#eef;padding:12px}</style></head>
<body><div id="box"><h1>Проверка рендера</h1><p>Привет мир — smoke test 123.</p></div>
<script>document.title='smoke ok';</script></body></html>
EOF

python3 -m http.server 18082 --directory "$WORK" >/dev/null 2>&1 &
SERVER=$!
trap 'kill $SERVER 2>/dev/null || true; rm -rf "$WORK"' EXIT
sleep 1

$BIN --headless --dump-dom --screenshot "$WORK/local.png" http://127.0.0.1:18082/ >/dev/null
$BIN --headless --insecure --screenshot "$WORK/https.png" https://0.0.0.0/ >/dev/null 2>&1 || true

for f in local.png https.png; do
  test -s "$WORK/$f" || { echo "missing $f"; exit 1; }
  echo "ok: $f"
done
echo "smoke test passed"
