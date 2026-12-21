#!/bin/sh
# Compare block volume settings: hydrate from the stage mount to /data (or spread the packs
# over the directories in SPREAD), probe uncached reads, then run service_load.py cold and warm.
# Environment: MANIFEST, PSTD_REVISION, RUN, SPREAD (optional, comma-separated), THREADS.
set -eu
OUT=/results/$RUN
mkdir -p /w "$OUT"
cd /bench/tests
{
  python3 hydrate.py /index /data/index "$MANIFEST" --threads "${THREADS:-16}" ${SPREAD:+--spread "$SPREAD"}
  python3 volume_probe.py /data/index "$MANIFEST"
  python3 -u service_load.py /data/index "$MANIFEST" /w/cold /w/cold.json --caches cold --clients 1,4,16,64
  python3 -u service_load.py /data/index "$MANIFEST" /w/warm /w/warm.json --caches warm --clients 1,4,16
  echo done
} 2>&1 | tee /w/volume.log
cp /w/volume.log /w/cold.json /w/warm.json "$OUT/"
