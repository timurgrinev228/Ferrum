#!/usr/bin/env bash
# Local HTML/CSS/JS feature fixtures for the headless browser.
set -euo pipefail
cd "$(dirname "$0")/.."

BIN=./target/release/ferrum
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

RUNNER=()
if command -v timeout >/dev/null; then RUNNER=(timeout 30s); fi

cat >"$WORK/dom-basics.html" <<'HTML'
<!doctype html><html><head><title>compat dom</title></head><body>
<div id="p"><span id="c" class="z">x</span><span id="d">y</span></div>
<div id="e" data-user-id="7"></div>
<script>
let p = document.getElementById('p');
let n = document.createElement('b'); n.id = 'n';
p.insertBefore(n, document.getElementById('c'));
p.replaceChild(document.createElement('i'), document.getElementById('c'));
let e = document.getElementById('e');
e.classList.toggle('on', true);
console.log('COMPAT dom-basics', p.children.length, e.dataset.userId,
            e.classList.contains('on'), p.getElementsByTagName('B').length);
</script>
</body></html>
HTML

cat >"$WORK/css-style.html" <<'HTML'
<!doctype html><html><head><title>compat css</title>
<style>#x { color: rgb(255,0,0); font-size: 20px; display: block }</style>
</head><body><div id="x">css</div>
<script>
let cs = getComputedStyle(document.getElementById('x'));
console.log('COMPAT css-style', cs.color, cs.fontSize, cs.display,
            matchMedia('(min-width: 800px)').matches);
</script>
</body></html>
HTML

cat >"$WORK/js-es.html" <<'HTML'
<!doctype html><html><head><title>compat js</title></head><body>
<script>
const xs = [1, 2, 3];
let mapped = xs.map(x => x * x).filter(x => x > 2).join(',');
let keys = JSON.stringify(Object.keys({a: 1, b: 2}));
let flat = [1, [2, 3]].flat().join('-');
console.log('COMPAT js-es', mapped, keys, flat, `tpl:${1 + 2}`);
</script>
</body></html>
HTML

cat >"$WORK/events.html" <<'HTML'
<!doctype html><html><head><title>compat events</title></head><body>
<div id="wrap"><span id="child">x</span></div>
<script>
let seen = [];
let child = document.getElementById('child');
document.addEventListener('click', e => seen.push('doc:' + e.currentTarget.nodeName), true);
child.addEventListener('click', e => {
  seen.push('target:' + e.target.id);
  e.stopPropagation();
});
child.click();
console.log('COMPAT events', seen.join(','));
</script>
</body></html>
HTML

cat >"$WORK/timers-storage.html" <<'HTML'
<!doctype html><html><head><title>compat timers</title></head><body>
<script>
setTimeout(() => console.log('COMPAT timers timer'), 0);
requestAnimationFrame(() => console.log('COMPAT timers raf'));
localStorage.setItem('k', 'v');
document.cookie = 'a=1';
console.log('COMPAT storage', localStorage.getItem('k'), document.cookie);
</script>
</body></html>
HTML

run_case() {
  local name=$1 expected
  shift
  local out="$WORK/$name.out" err="$WORK/$name.err"
  if ! "${RUNNER[@]}" "$BIN" --headless --dump-dom --width 1024 --height 768 \
    "http://127.0.0.1:$PORT/$name.html" >"$out" 2>"$err"; then
    echo "FAIL $name: browser exited nonzero" >&2
    sed -n '1,10p' "$err" >&2
    return 1
  fi
  for expected in "$@"; do
    if ! grep -Fqx "$expected" "$out"; then
      echo "FAIL $name: expected '$expected'" >&2
      grep '^log:' "$out" >&2 || true
      sed -n '1,10p' "$err" >&2
      return 1
    fi
  done
  echo "ok: $name"
}

failed=0
total=0
check() { total=$((total + 1)); run_case "$@" || failed=$((failed + 1)); }
check dom-basics     'log: COMPAT dom-basics 3 7 true 1'
check css-style      'log: COMPAT css-style rgb(255, 0, 0) 20px block true'
check js-es          'log: COMPAT js-es 4,9 ["a","b"] 1-2-3 tpl:3'
check events         'log: COMPAT events doc:#document,target:child'
check timers-storage 'log: COMPAT storage v a=1' 'log: COMPAT timers raf' 'log: COMPAT timers timer'

echo "compat: $((total - failed))/$total checks passed"
exit "$failed"
