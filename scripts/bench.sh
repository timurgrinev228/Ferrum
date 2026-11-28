#!/usr/bin/env bash
# Benchmark headless loads: wall-clock time and peak RSS via `/usr/bin/time -v`.
# Targets: example.com < 1s and < 35MB, Wikipedia portal < 1s and < 100MB/tab,
#          local 500k DOM < 100MB. Time/RSS verdicts are printed together.
# Usage: BENCH_RUNS=3 ./scripts/bench.sh [url ...]
#        ./scripts/bench.sh bench-500k
set -euo pipefail
cd "$(dirname "$0")/.."

export CARGO_TARGET_DIR=/tmp/target-agent-L
export FERRUM_FAST_METRICS=1
BIN=${BENCH_BIN:-}
if [[ -z "$BIN" ]]; then
  if [[ -x "$CARGO_TARGET_DIR/release/ferrum" ]]; then
    BIN="$CARGO_TARGET_DIR/release/ferrum"
  else
    BIN=./target/release/ferrum
  fi
fi
if [[ "${BENCH_BUILD:-0}" == "1" ]]; then
  cargo build --release -p ferrum -q
  BIN="$CARGO_TARGET_DIR/release/ferrum"
fi

RUNS=${BENCH_RUNS:-3}
TIMEOUT=${BENCH_TIMEOUT:-60}
[[ "$RUNS" =~ ^[1-9][0-9]*$ ]] || { echo "BENCH_RUNS must be a positive integer" >&2; exit 2; }
[[ "$TIMEOUT" =~ ^[1-9][0-9]*$ ]] || { echo "BENCH_TIMEOUT must be a positive integer" >&2; exit 1; }
[[ -x "$BIN" ]] || { echo "missing $BIN; run: cargo build --release -p ferrum" >&2; exit 1; }
command -v awk >/dev/null || { echo "awk is required" >&2; exit 1; }
command -v python3 >/dev/null || { echo "python3 is required" >&2; exit 1; }

# GNU time: prefer /usr/bin/time, fall back to the cross-bin path on Bedrock.
TIME_BIN=${BENCH_TIME_BIN:-}
if [[ -z "$TIME_BIN" ]]; then
  for candidate in /usr/bin/time /bedrock/cross/bin/time; do
    if [[ -x "$candidate" ]]; then TIME_BIN=$candidate; break; fi
  done
fi
if [[ -n "$TIME_BIN" ]] && ! "$TIME_BIN" -v true 2>&1 | grep -Fq 'Maximum resident set size'; then
  echo "note: $TIME_BIN has no -v; sampling VmHWM from /proc instead" >&2
  TIME_BIN=
fi
if [[ -z "$TIME_BIN" ]]; then
  echo "note: GNU time not found; sampling VmHWM from /proc instead" >&2
fi

RUNNER=()
if command -v timeout >/dev/null; then RUNNER=(timeout "${TIMEOUT}s"); fi

WORK=$(mktemp -d)
SERVER_PID=
cleanup() {
  [[ -n "$SERVER_PID" ]] && kill "$SERVER_PID" 2>/dev/null || true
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

# Parse "Elapsed (wall clock) time (h:mm:ss or m:ss): 0m 1.23s" into seconds.
time_elapsed() {
  awk -F': ' '/Elapsed \(wall clock\)/ {
    v = $2
    if (v ~ /^[0-9]+m [0-9.]+s$/) { split(v, a, /[m s]+/); printf "%.3f", a[1] * 60 + a[2]; exit }
    if (v ~ /^[0-9]+:[0-9:.]+$/)   { split(v, a, /:/);        printf "%.3f", a[1] * 60 + a[2]; exit }
    print v; exit
  }' "$1" 2>/dev/null || true
}

# Runs one load and prints: elapsed_s peak_rss_kb exit_code.
measure() {
  local url=$1 out=$2 err=$3
  local tf="$WORK/time.$BASHPID" start end rc=0 peak=0 elapsed pid now deadline
  rm -f "$tf"
  start=$(date +%s.%N)

  if [[ -n "$TIME_BIN" ]]; then
    "$TIME_BIN" -v -o "$tf" "${RUNNER[@]}" "$BIN" --headless \
      --screenshot "$WORK/shot.png" --width 1024 --height 768 \
      "$url" >"$out" 2>"$err" || rc=$?
    end=$(date +%s.%N)
    peak=$(awk '/Maximum resident set size \(kbytes\):/ { print $NF; exit }' "$tf" 2>/dev/null || true)
    [[ "$peak" =~ ^[0-9]+$ ]] || peak=0
    elapsed=$(time_elapsed "$tf")
  else
    deadline=$(awk -v s="$start" -v t="$TIMEOUT" 'BEGIN { printf "%.0f", (s + t) * 1000 }')
    "$BIN" --headless --screenshot "$WORK/shot.png" --width 1024 --height 768 \
      "$url" >"$out" 2>"$err" &
    pid=$!
    while kill -0 "$pid" 2>/dev/null; do
      if [[ -r "/proc/$pid/status" ]]; then
        now=$(awk '/^VmHWM:/ { print $2; exit }' "/proc/$pid/status" 2>/dev/null || true)
        [[ "$now" =~ ^[0-9]+$ ]] && (( now > peak )) && peak=$now
      fi
      now=$(awk -v t="$(date +%s.%N)" 'BEGIN { printf "%.0f", t * 1000 }')
      if (( now >= deadline )); then
        echo "timeout ${TIMEOUT}s: $url" >&2
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
        rc=124
        break
      fi
      sleep 0.02
    done
    if (( rc == 0 )); then
      if wait "$pid"; then rc=0; else rc=$?; fi
    fi
    end=$(date +%s.%N)
    elapsed=
  fi
  [[ -n "$elapsed" ]] || elapsed=$(awk -v s="$start" -v e="$end" 'BEGIN { printf "%.3f", e - s }')
  rm -f "$tf"
  printf '%s %s %s\n' "$elapsed" "$peak" "$rc"
}

limit_for_url() {
  case "$1" in
    *example.com*)   printf '%s\n' "${BENCH_EXAMPLE_LIMIT_KB:-35840}" ;;
    *wikipedia.org*) printf '%s\n' "${BENCH_WIKI_LIMIT_KB:-102400}" ;;
    *500k*)          printf '%s\n' "${BENCH_500K_LIMIT_KB:-102400}" ;;
    *)               printf '0\n' ;;
  esac
}

time_limit_for_url() {
  case "$1" in
    *example.com*)   printf '%s\n' "${BENCH_EXAMPLE_TIME_S:-1.0}" ;;
    *wikipedia.org*) printf '%s\n' "${BENCH_WIKI_TIME_S:-1.0}" ;;
    *500k*)          printf '%s\n' "${BENCH_500K_TIME_S:-1.0}" ;;
    *)               printf '0\n' ;;
  esac
}

# 1 = PASS, 0 = FAIL, -1 = no target.
status_word() {
  case "$1" in
    1) printf 'PASS' ;;
    0) printf 'FAIL' ;;
    *) printf 'SKIP' ;;
  esac
}

MODE=
if [[ "${1:-}" == "bench-500k" ]]; then MODE=bench-500k; shift; fi

URLS=(
  "${BENCH_URL_1:-https://example.com/}"
  "${BENCH_URL_2:-https://en.wikipedia.org/wiki/Main_Page}"
)
if (($#)); then URLS=("$@"); fi

if [[ "$MODE" == "bench-500k" ]]; then
  [[ -n "${BENCH_RUNS:-}" ]] || RUNS=1
  [[ -x tests/fixtures/gen-500k.sh ]] || { echo "missing fixture generator" >&2; exit 1; }
  bash tests/fixtures/gen-500k.sh
  PORT=$(free_port)
  python3 -m http.server "$PORT" --bind 127.0.0.1 --directory tests/fixtures >"$WORK/server.log" 2>&1 &
  SERVER_PID=$!
  wait_port "$PORT" || { echo "local fixture server did not start" >&2; exit 1; }
  URLS=("http://127.0.0.1:$PORT/500k.html")
fi

failed=0
for url in "${URLS[@]}"; do
  slug=$(printf '%s' "$url" | tr -c 'A-Za-z0-9' '_')
  data="$WORK/$slug.dat"
  : >"$data"

  echo "=== $url"
  printf '%-6s %10s %12s\n' run seconds maxrss_kb
  for ((i = 1; i <= RUNS; i++)); do
    read -r elapsed peak rc < <(measure "$url" "$WORK/out" "$WORK/err")
    printf '%-6s %10s %12s\n' "$i" "$elapsed" "$peak"
    printf '%s %s %s\n' "$elapsed" "$peak" "$rc" >>"$data"
    if (( rc != 0 )); then
      echo "  rc=$rc: $(head -n 1 "$WORK/err")" >&2
      failed=1
    fi
  done
  read -r n ok avg min max peak < <(
    awk '
      { n++; sum += $1; if (n == 1 || $1 < min) min = $1; if ($1 > max) max = $1;
        if ($2 > peak) peak = $2; if ($3 == 0) ok++ }
      END { if (n) printf "%d %d %.3f %.3f %.3f %d\n", n, ok, sum / n, min, max, peak;
            else print "0 0 0 0 0 0" }
    ' "$data"
  )
  printf 'summary runs=%d ok=%d avg=%ss min=%ss max=%ss peak_rss=%skB\n' \
    "$n" "$ok" "$avg" "$min" "$max" "$peak"

  rss_limit=$(limit_for_url "$url")
  time_limit=$(time_limit_for_url "$url")

  rss_ok=-1
  if (( rss_limit > 0 )); then
    if (( peak > 0 && peak <= rss_limit )); then rss_ok=1; else rss_ok=0; fi
  fi
  time_ok=-1
  if awk -v t="$time_limit" 'BEGIN { exit !(t > 0) }'; then
    if awk -v a="$avg" -v t="$time_limit" 'BEGIN { exit !(a > 0 && a < t) }'; then time_ok=1; else time_ok=0; fi
  fi

  if (( time_ok == 0 || rss_ok == 0 )); then failed=1; fi
  printf 'RESULT %s: time %s (avg=%ss target=%ss) | rss %s (peak=%skB target=%skB)\n' \
    "$(status_word "$(( time_ok == 0 || rss_ok == 0 ? 0 : (time_ok == 1 || rss_ok == 1 ? 1 : -1) ))")" \
    "$(status_word "$time_ok")" "$avg" "$time_limit" \
    "$(status_word "$rss_ok")" "$peak" "$rss_limit"
done

exit "$failed"
