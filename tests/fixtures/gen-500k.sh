#!/usr/bin/env bash
# Generate tests/fixtures/500k.html: exactly 500000 <div> nodes.
# Usage: tests/fixtures/gen-500k.sh [count] [output]
set -euo pipefail
cd "$(dirname "$0")/../.."

COUNT=${1:-500000}
OUT=${2:-tests/fixtures/500k.html}
[[ "$COUNT" =~ ^[1-9][0-9]*$ ]] || { echo "count must be a positive integer" >&2; exit 2; }
command -v python3 >/dev/null || { echo "python3 is required" >&2; exit 1; }

mkdir -p "$(dirname "$OUT")"
python3 - "$COUNT" "$OUT" <<'PY'
import sys

count = int(sys.argv[1])
out = sys.argv[2]
tmp = out + ".tmp"
with open(tmp, "w", encoding="utf-8") as f:
    f.write('<!doctype html><html><head><meta charset="utf-8">'
            '<title>500k DOM</title><style>.row{font-size:12px}</style></head>'
            '<body><main id="root">\n')
    for i in range(count):
        f.write('<div class="row" data-i="%d">node %d</div>\n' % (i, i))
    f.write('</main></body></html>\n')
import os
os.replace(tmp, out)
PY

echo "generated $OUT ($COUNT <div> nodes)"
