#!/bin/sh
# Long-running SPCS service: hydrate the generation from the stage mount (/index) to the
# block volume (/data), publish it with a sandbox policy, serve it and relay port 7000.
# Environment: MANIFEST, TOKEN, SCOPES (comma-separated), THREADS (default 16).
set -eu
python3 /bench/tests/hydrate.py /index /data/index "$MANIFEST" --threads "${THREADS:-16}"
mkdir -p /state /run/mi
python3 - <<PY
import json, time
m = json.load(open("/data/index/manifests/$MANIFEST.json"))
json.dump({"epoch": m["policy_epoch"], "source_watermark": m["source_watermark"],
           "grants": {"$TOKEN": "$SCOPES".split(",")}, "deleted": [],
           "expires_unix": int(time.time()) + 7 * 86400}, open("/state/policy.json", "w"))
open("/state/current", "w").write("$MANIFEST")
PY
rm -f /run/mi/search.sock
/bench/target/release/mail-index serve --root /data/index --state /state --socket /run/mi/search.sock &
for i in $(seq 1 100); do [ -S /run/mi/search.sock ] && break; sleep 0.1; done
exec python3 /bench/tests/relay.py /run/mi/search.sock 7000
