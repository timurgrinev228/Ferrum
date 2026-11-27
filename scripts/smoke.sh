#!/usr/bin/env bash
# Smoke test: local HTML/CSS/JS/DOM, HTTPS (live + local TLS), synthetic h2/h3 hooks.
# SMOKE_SKIP_HTTPS=1 skips the network legs; SMOKE_BUILD=1 rebuilds first.
set -euo pipefail
cd "$(dirname "$0")/.."

# Smoke tests exercise inline JS explicitly; normal first paint defers scripts.
export FERRUM_FULL_JS=1

export CARGO_TARGET_DIR=/tmp/target-agent-L
BIN=${SMOKE_BIN:-}
if [[ -z "$BIN" ]]; then
  if [[ -x "$CARGO_TARGET_DIR/release/ferrum" ]]; then
    BIN="$CARGO_TARGET_DIR/release/ferrum"
  else
    BIN=./target/release/ferrum
  fi
fi
if [[ "${SMOKE_BUILD:-0}" == "1" ]]; then
  cargo build --release -p ferrum -q
  BIN="$CARGO_TARGET_DIR/release/ferrum"
fi
[[ -x "$BIN" ]] || { echo "missing $BIN; run: cargo build --release -p ferrum" >&2; exit 1; }
command -v python3 >/dev/null || { echo "python3 is required" >&2; exit 1; }

WORK=$(mktemp -d)
SERVER_PID=
TLS_PID=
PROTO_PID=
cleanup() {
  for pid in "$PROTO_PID" "$TLS_PID" "$SERVER_PID"; do
    [[ -n "$pid" ]] && kill "$pid" 2>/dev/null || true
  done
  rm -rf "$WORK"
}
trap cleanup EXIT

free_port() {
  python3 - <<'PY'
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
}

wait_port() {
  local port=$1
  for _ in {1..50}; do
    if python3 -c 'import socket,sys; s=socket.socket(); s.settimeout(0.2); sys.exit(0 if s.connect_ex(("127.0.0.1", int(sys.argv[1]))) == 0 else 1)' "$port"; then
      return 0
    fi
    sleep 0.1
  done
  return 1
}

is_png() {
  python3 -c 'import sys; sys.exit(0 if open(sys.argv[1], "rb").read(8) == b"\x89PNG\r\n\x1a\n" else 1)' "$1"
}

RUNNER=()
if command -v timeout >/dev/null; then RUNNER=(timeout 60s); fi

# Render one URL; assert a valid PNG. Output goes to $WORK/<name>.{out,err}.
render_case() {
  local name=$1 url=$2 shift_args=()
  shift 2
  shift_args=("$@")
  local out="$WORK/$name.out" err="$WORK/$name.err" png="$WORK/$name.png"
  if ! "${RUNNER[@]}" "$BIN" --headless --dump-dom --dump-text "${shift_args[@]}" \
    --screenshot "$png" --width 1024 --height 768 "$url" >"$out" 2>"$err"; then
    echo "FAIL $name: browser exited nonzero" >&2
    sed -n '1,12p' "$err" >&2
    return 1
  fi
  test -s "$png" || { echo "FAIL $name: missing screenshot" >&2; return 1; }
  is_png "$png" || { echo "FAIL $name: bad PNG signature" >&2; return 1; }
}

cat >"$WORK/index.html" <<'EOF'
<!doctype html><html><head><title>Smoke</title>
<style>body{font-size:16px}h1{font-size:28px}#box{width:420px;background:#eef;padding:12px}</style></head>
<body><div id="box" class="card" data-role="panel"><h1>Проверка рендера</h1>
<p>Привет мир — smoke test 123.</p><span id="dyn">before</span></div>
<script>
document.title = 'smoke ok';
console.log('smoke ok');
var box = document.getElementById('box');
var added = document.createElement('b');
added.id = 'added';
added.textContent = 'dynamic';
box.appendChild(added);
var cs = getComputedStyle(box);
console.log('STYLE ' + cs.fontSize + ' ' + box.className + ' ' + box.getAttribute('data-role'));
var dyn = document.getElementById('dyn');
dyn.addEventListener('click', function () { console.log('CLICK ok'); });
dyn.click();
</script></body></html>
EOF

PORT=$(free_port)
python3 -m http.server "$PORT" --bind 127.0.0.1 --directory "$WORK" >"$WORK/server.log" 2>&1 &
SERVER_PID=$!
wait_port "$PORT" || { echo "local http server did not start on $PORT" >&2; exit 1; }

LOCAL_URL="http://127.0.0.1:$PORT/"
render_case local "$LOCAL_URL"
checks=0
failed=0
check() {
  checks=$((checks + 1))
  if ! grep -Fq "$1" "$WORK/local.out"; then
    echo "FAIL local: missing '$1'" >&2
    grep '^log:' "$WORK/local.out" >&2 || true
    failed=$((failed + 1))
  fi
}
check 'title: smoke ok'
check 'log: smoke ok'
check 'log: STYLE 16px card panel'
check 'log: CLICK ok'
check 'id="added"'
check 'dynamic'
check 'Привет мир'
if (( failed == 0 )); then echo "ok: local.png (DOM, CSS, JS, layout)"; fi

# Optional local TLS leg: self-signed cert, browser runs with --insecure.
if [[ "${SMOKE_SKIP_HTTPS:-0}" == "1" ]]; then
  echo "skip: https (SMOKE_SKIP_HTTPS=1)"
else
  if command -v openssl >/dev/null; then
    openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=localhost \
      -keyout "$WORK/key.pem" -out "$WORK/cert.pem" >/dev/null 2>&1
    if [[ -s "$WORK/cert.pem" ]]; then
      TLS_PORT=$(free_port)
      TLS_DIR="$WORK/tls"
      mkdir -p "$TLS_DIR"
      cp "$WORK/index.html" "$TLS_DIR/index.html"
      python3 - "$TLS_PORT" "$TLS_DIR" "$WORK/cert.pem" "$WORK/key.pem" <<'PY' >"$WORK/tls.log" 2>&1 &
import http.server, ssl, sys
port, root, cert, key = sys.argv[1:5]
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain(cert, key)
handler = lambda *a, **kw: http.server.SimpleHTTPRequestHandler(*a, directory=root, **kw)
srv = http.server.ThreadingHTTPServer(("127.0.0.1", int(port)), handler)
srv.socket = ctx.wrap_socket(srv.socket, server_side=True)
srv.serve_forever()
PY
      TLS_PID=$!
      if wait_port "$TLS_PORT" && render_case local-tls "https://127.0.0.1:$TLS_PORT/" --insecure; then
        echo "ok: local HTTPS (self-signed, --insecure)"
      else
        echo "FAIL: local HTTPS render" >&2
        sed -n '1,12p' "$WORK/local-tls.err" >&2 || true
        failed=$((failed + 1))
      fi
    else
      echo "skip: local HTTPS (cert generation failed)"
    fi
  else
    echo "skip: local HTTPS (openssl unavailable)"
  fi

  if render_case https https://example.com/ --insecure; then
    echo "ok: https.png (example.com)"
  else
    echo "FAIL: https render" >&2
    sed -n '1,12p' "$WORK/https.err" >&2
    failed=$((failed + 1))
  fi
fi

# Synthetic protocol servers: pass <port> <docroot>, serve index.html.
# Hook: SMOKE_H2_SERVER="python3 tests/fixtures/h2_server.py" (same for h3).
# Auto-detected from tests/fixtures/{h2,h3}_server.py once those land.
protocol_case() {
  local proto=$1 cmd_str=$2 url_override=$3 port scheme url
  port=$(free_port)
  scheme=http
  if [[ "$proto" == h3 ]]; then scheme=https; fi
  url=${url_override:-$scheme://127.0.0.1:$port/}
  local -a cmd=()
  read -r -a cmd <<<"$cmd_str"
  "${cmd[@]}" "$port" "$WORK" >"$WORK/$proto-server.log" 2>&1 &
  PROTO_PID=$!
  if ! wait_port "$port"; then
    echo "skip: synthetic $proto server did not start" >&2
    kill "$PROTO_PID" 2>/dev/null || true
    PROTO_PID=
    return 0
  fi
  if render_case "$proto" "$url" --insecure; then
    echo "ok: synthetic $proto server"
  else
    echo "FAIL: synthetic $proto render" >&2
    PROTO_PID=
    return 1
  fi
  kill "$PROTO_PID" 2>/dev/null || true
  PROTO_PID=
}

for proto in h2 h3; do
  server_cmd=""
  url_override=""
  if [[ "$proto" == h2 ]]; then
    server_cmd=${SMOKE_H2_SERVER:-}
    url_override=${SMOKE_H2_URL:-}
  else
    server_cmd=${SMOKE_H3_SERVER:-}
    url_override=${SMOKE_H3_URL:-}
  fi
  if [[ "${SMOKE_SKIP_PROTO:-0}" == "1" ]]; then
    echo "skip: synthetic $proto (SMOKE_SKIP_PROTO=1)"
    continue
  fi
  if [[ -z "$server_cmd" && -f "tests/fixtures/${proto}_server.py" ]]; then
    server_cmd="python3 tests/fixtures/${proto}_server.py"
  fi
  if [[ -z "$server_cmd" ]]; then
    echo "skip: synthetic $proto server (not landed yet)"
    continue
  fi
  protocol_case "$proto" "$server_cmd" "$url_override" || failed=$((failed + 1))
done

if (( failed )); then
  echo "smoke test FAILED ($failed)" >&2
  exit 1
fi
echo "smoke test passed ($checks local checks)"
