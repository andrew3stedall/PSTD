-- Run the combined searches of `bench.advanced` on the kept 45M index, as option C of
-- docs/decisions/ADR-0004-search-index-from-disk.md serves it.
-- Results: docs/operations/search-index-45m-combined.md. Image: tests/spcs/Dockerfile.
-- Set the task's time to a few hours from now. Wait for the log line "finished", then clean up:
-- the volume is billed until the service is dropped. The stage is only read.
USE SCHEMA MAIL_SEARCH.IDX;
USE WAREHOUSE PSTD_SEARCH_WH;
CREATE COMPUTE POOL IF NOT EXISTS PSTD_DISK_S_POOL MIN_NODES = 1 MAX_NODES = 1 INSTANCE_FAMILY = CPU_X64_S
  AUTO_RESUME = TRUE INITIALLY_SUSPENDED = TRUE AUTO_SUSPEND_SECS = 300;
CREATE OR REPLACE TASK PSTD_DISK_STOP WAREHOUSE = PSTD_SEARCH_WH
  SCHEDULE = 'USING CRON 15 15 22 12 * UTC'
AS ALTER COMPUTE POOL PSTD_DISK_S_POOL SUSPEND;
ALTER TASK PSTD_DISK_STOP RESUME;
CREATE SERVICE MAIL_SEARCH.IDX.MAIL_INDEX_COMBINED IN COMPUTE POOL PSTD_DISK_S_POOL MIN_INSTANCES = 1 MAX_INSTANCES = 1 FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:14
    command: ["python3", "-u", "/bench/tests/compare_index.py", "serve", "/stage", "/disk"]
    env:
      COPY_THREADS: "16"
      MIX: "advanced"
      RUNS: "C:pairs:1:55:0:0,C:pairs:10:60:5:0,C:pairs:25:60:5:0,C:pairs:50:60:5:0"
    resources:
      requests: {cpu: 1.5, memory: 7Gi}
      limits: {cpu: 3, memory: 8Gi}
    volumeMounts:
    - {name: stage, mountPath: /stage}
    - {name: disk, mountPath: /disk}
  volumes:
  - name: stage
    source: stage
    stageConfig:
      name: "@MAIL_SEARCH.IDX.INDEX_LARGE_PARTS"
      metadataCache: 1h
      resources:
        requests: {cpu: 0.5, memory: 1Gi}
        limits: {cpu: 2, memory: 2Gi}
  - name: disk
    source: block
    size: 300Gi
    blockConfig: {iops: 10000, throughput: 1000, snapshotOnDelete: false}
$$;

-- Clean up. The stage keeps the index.
DROP SERVICE IF EXISTS MAIL_INDEX_COMBINED FORCE;
DROP COMPUTE POOL IF EXISTS PSTD_DISK_S_POOL;
DROP TASK IF EXISTS PSTD_DISK_STOP;
