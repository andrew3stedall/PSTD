#!/bin/sh
# Hydrate the generation from the stage mount to node-local disk, verify it, then run
# service_load.py against the local copy. Set STAGE_RUN=1 to also run it on the stage mount
# (slow: every uncached 4 KiB read is an object-store round trip).
# Environment: MANIFEST, PSTD_REVISION, RUN, CLIENTS (default 1,4,16,64), THREADS (default 16).
set -u
CLIENTS=${CLIENTS:-1,4,16,64}
OUT=/results/$RUN
mkdir -p /w "$OUT"
cd /bench/tests
save() { for f in "$@"; do [ -f "/w/$f" ] && cp "/w/$f" "$OUT/$f"; done; }

python3 /bench/tests/hydrate.py /index /local/index "$MANIFEST" --threads "${THREADS:-16}" | tee /w/hydrate.json
save hydrate.json
python3 -u service_load.py /local/index "$MANIFEST" /w/local /w/local.json --clients "$CLIENTS" 2>&1 | tee /w/local.log
save local.json local.log

if [ "${STAGE_RUN:-0}" = 1 ]; then
  python3 -u service_load.py /index "$MANIFEST" /w/stage /w/stage.json --clients "$CLIENTS" 2>&1 | tee /w/stage.log
  save stage.json stage.log
fi
echo done
