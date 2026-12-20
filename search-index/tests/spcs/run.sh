#!/bin/sh
# Runs service_load.py against the index on the stage mount, then against a copy of the
# same files on the node's local disk. Results go to the writable results mount.
# Environment: MANIFEST, PSTD_REVISION, RUN, CLIENTS (default 1,4,16,64).
set -u
CLIENTS=${CLIENTS:-1,4,16,64}
OUT=/results/$RUN
mkdir -p /w "$OUT"
log() { echo "$(date -u +%FT%TZ) $*"; }
cd /bench/tests

log "stage run"
python3 service_load.py /index "$MANIFEST" /w/stage /w/stage.json --clients "$CLIENTS" > /w/stage.log 2>&1
echo "exit $?" >> /w/stage.log
cat /w/stage.log

log "copy to local disk"
start=$(date +%s.%N)
mkdir -p /local/index/manifests /local/index/packs
cp /index/manifests/"$MANIFEST".json /local/index/manifests/
python3 -c "
import json, shutil, sys
m = json.load(open('/index/manifests/$MANIFEST.json'))
for p in m['packs']:
    shutil.copyfile('/index/' + p['path'], '/local/index/' + p['path'])
"
end=$(date +%s.%N)
echo "{\"copy_seconds\": $(echo "$end - $start" | awk '{print $1 - $3}'), \"bytes\": $(du -sb /local/index | cut -f1)}" > /w/copy.json
cat /w/copy.json

log "local run"
python3 service_load.py /local/index "$MANIFEST" /w/local /w/local.json --clients "$CLIENTS" > /w/local.log 2>&1
echo "exit $?" >> /w/local.log
cat /w/local.log

for f in stage.json stage.log copy.json local.json local.log; do
  [ -f /w/$f ] && cp /w/$f "$OUT/$f"
done
log "done"
