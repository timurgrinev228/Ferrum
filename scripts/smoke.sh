#!/usr/bin/env bash
# Smoke test: build, render a local page with DOM/CSS/JS checks, then a HTTPS page.
# SMOKE_SKIP_HTTPS=1 skips the network leg.
set -euo pipefail
cd "$(dirname "$0")/.."

BIN=./target/release/ferrum
# Use the existing release binary by default; SMOKE_BUILD=1 rebuilds first.
if [[ "${SMOKE_BUILD:-0}" == "1" ]]; then
  cargo build --release -p ferrum -q
fi
[[ -x "$BIN" ]] || { echo "missing $BIN; run: cargo build --release -p ferrum" >&2; exit 1; }
command -v python3 >/dev/null || { echo "python3 is required" >&2; exit 1; }

WORK=$(mktemp -d)
PORT=$(python3 - <<'PY'
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
)
python3 -m http.server "$PORT" --bind 127.0.0.1 --directory "$WORK" >"$WORK/server.log" 2>&1 &
SERVER=$!
trap 'kill "$SERVER" 2>/dev/null || true; rm -rf "$WORK"' EXIT

ready=0
for _ in {1..50}; do
  if python3 -c 'import socket,sys; s=socket.socket(); s.settimeout(0.2); sys.exit(0 if s.connect_ex(("127.0.0.1", int(sys.argv[1]))) == 0 else 1)' "$PORT"; then
    ready=1
    break
  fi
  sleep 0.1
done
(( ready )) || { echo "local http server did not start on $PORT" >&2; exit 1; }

cat >"$WORK/index.html" <<'EOF'
<!doctype html><html><head><title>Smoke</title>
<style>body{font-size:16px}h1{font-size:28px}#box{width:420px;background:#eef;padding:12px}</style></head>
<body><div id="box"><h1>Проверка рендера</h1><p>Привет мир — smoke test 123.</p></div>
<script>document.title='smoke ok';console.log('smoke ok');</script></body></html>
EOF

RUNNER=()
if command -v timeout >/dev/null; then RUNNER=(timeout 60s); fi
URL="http://127.0.0.1:$PORT/"

"${RUNNER[@]}" "$BIN" --headless --dump-dom --dump-text \
  --screenshot "$WORK/local.png" --width 1024 --height 768 \
  "$URL" >"$WORK/local.out" 2>"$WORK/local.err"

is_png() {
  python3 -c 'import sys; sys.exit(0 if open(sys.argv[1], "rb").read(8) == b"\x89PNG\r\n\x1a\n" else 1)' "$1"
}

test -s "$WORK/local.png" || { echo "missing local.png" >&2; exit 1; }
is_png "$WORK/local.png" || { echo "bad local.png signature" >&2; exit 1; }
grep -Fq 'title: smoke ok' "$WORK/local.out" || { echo "JS did not update title" >&2; exit 1; }
grep -Fqx 'log: smoke ok' "$WORK/local.out" || { echo "JS console.log missing" >&2; exit 1; }
grep -Fq 'Привет мир' "$WORK/local.out" || { echo "layout text missing" >&2; exit 1; }
echo "ok: local.png (DOM, CSS, JS, layout)"

if [[ "${SMOKE_SKIP_HTTPS:-0}" == "1" ]]; then
  echo "skip: https (SMOKE_SKIP_HTTPS=1)"
else
  if "${RUNNER[@]}" "$BIN" --headless --insecure \
    --screenshot "$WORK/https.png" --width 1024 --height 768 \
    https://example.com/ >"$WORK/https.out" 2>"$WORK/https.err"; then
    test -s "$WORK/https.png" || { echo "missing https.png" >&2; exit 1; }
    is_png "$WORK/https.png" || { echo "bad https.png signature" >&2; exit 1; }
    echo "ok: https.png"
  else
    echo "FAIL: https render" >&2
    sed -n '1,20p' "$WORK/https.err" >&2
    exit 1
  fi
fi

echo "smoke test passed"
