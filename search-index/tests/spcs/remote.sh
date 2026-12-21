#!/bin/sh
# Client job for the long-running service. Environment: HOST, MANIFEST, RUN, CLIENTS.
set -u
OUT=/results/$RUN
mkdir -p "$OUT"
cd /bench/tests
python3 -u remote_load.py "$HOST" 7000 "$MANIFEST" "/results/inputs/expected-$MANIFEST.txt" /tmp/remote.json \
  --clients "${CLIENTS:-1,4,16,64}" 2>&1 | tee /tmp/remote.log
cp /tmp/remote.json /tmp/remote.log "$OUT/"
echo done
