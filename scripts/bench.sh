#!/usr/bin/env bash
# Benchmark headless loads: wall-clock time and peak RSS per page.
# Usage: BENCH_RUNS=3 ./scripts/bench.sh [url ...]
set -euo pipefail
cd "$(dirname "$0")/.."

BIN=./target/release/ferrum
RUNS=${BENCH_RUNS:-3}
TIMEOUT=${BENCH_TIMEOUT:-60}
URLS=(
  "${BENCH_URL_1:-https://example.com/}"
  "${BENCH_URL_2:-https://en.wikipedia.org/wiki/Rust_(programming_language)}"
)
if (($#)); then URLS=("$@"); fi

[[ "$RUNS" =~ ^[1-9][0-9]*$ ]] || { echo "BENCH_RUNS must be a positive integer" >&2; exit 2; }
[[ "$TIMEOUT" =~ ^[1-9][0-9]*$ ]] || { echo "BENCH_TIMEOUT must be a positive integer" >&2; exit 2; }
[[ -x "$BIN" ]] || { echo "missing $BIN; run: cargo build --release -p ferrum" >&2; exit 1; }
command -v awk >/dev/null || { echo "awk is required" >&2; exit 1; }

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# Runs one load and prints: elapsed_s peak_rss_kb exit_code.
# /usr/bin/time is optional; VmHWM from /proc is sampled when it is absent.
measure() {
  local url=$1 out=$2 err=$3
  local start end elapsed peak=0 pid rc= now deadline
  start=$(date +%s.%N)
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

  if [[ -z "$rc" ]]; then
    if wait "$pid"; then rc=0; else rc=$?; fi
  fi
  end=$(date +%s.%N)
  elapsed=$(awk -v s="$start" -v e="$end" 'BEGIN { printf "%.3f", e - s }')
  printf '%s %s %s\n' "$elapsed" "$peak" "$rc"
}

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
  awk '
    { n++; sum += $1; if (n == 1 || $1 < min) min = $1; if ($1 > max) max = $1;
      if ($2 > peak) peak = $2; if ($3 == 0) ok++ }
    END { if (n) printf "summary runs=%d ok=%d avg=%.3fs min=%.3fs max=%.3fs peak_rss=%dkB\n",
                       n, ok, sum / n, min, max, peak }
  ' "$data"
done

exit "$failed"
