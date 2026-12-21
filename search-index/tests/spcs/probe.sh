#!/bin/sh
# Probe each mounted index directory, then a local-disk copy. Streams to the log and saves
# to /results/$RUN/probe.jsonl. Environment: MANIFEST, RUN, PROBE_DIRS (default /index).
set -u
OUT=/results/$RUN
mkdir -p /w "$OUT"
cd /bench/tests
for d in ${PROBE_DIRS:-/index}; do
  python3 /bench/tests/stage_probe.py "$MANIFEST" "$d" | tee -a /w/probe.jsonl
done
first=$(echo ${PROBE_DIRS:-/index} | cut -d' ' -f1)
start=$(date +%s.%N)
mkdir -p /local/index/manifests /local/index/packs
python3 -c "
import json, shutil
m = json.load(open('$first/manifests/$MANIFEST.json'))
shutil.copyfile('$first/manifests/$MANIFEST.json', '/local/index/manifests/$MANIFEST.json')
for p in m['packs']:
    shutil.copyfile('$first/' + p['path'], '/local/index/' + p['path'])
"
end=$(date +%s.%N)
echo "{\"test\": \"copy_to_local\", \"from\": \"$first\", \"seconds\": $(echo "$end $start" | awk '{print $1 - $2}'), \"bytes\": $(du -sb /local/index | cut -f1)}" | tee -a /w/probe.jsonl
python3 /bench/tests/stage_probe.py "$MANIFEST" /local/index | tee -a /w/probe.jsonl
cp /w/probe.jsonl "$OUT/probe.jsonl"
echo done
