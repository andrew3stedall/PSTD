-- Compare larger parts (A), a small preload (B) and pair packs (C) on a 45M index (#722).
-- Results: docs/operations/search-index-45m-disk.md. Image: tests/spcs/Dockerfile.
-- Run part 1, wait for the log line "published", then run part 2. Drop each service once it logs
-- "finished": its volume is billed until then, even while the pool is suspended.

-- Part 1: build the index and copy it to a stage. Set the task's date to a few hours from now.
USE SCHEMA MAIL_SEARCH.IDX;
USE WAREHOUSE PSTD_SEARCH_WH;
CREATE STAGE IF NOT EXISTS INDEX_LARGE_PARTS ENCRYPTION = (TYPE = 'SNOWFLAKE_SSE') COMMENT = '45M-message index with large parts and pair packs, for #722';
CREATE COMPUTE POOL IF NOT EXISTS PSTD_BIG_POOL MIN_NODES = 1 MAX_NODES = 1 INSTANCE_FAMILY = HIGHMEM_X64_M
  AUTO_RESUME = TRUE INITIALLY_SUSPENDED = TRUE AUTO_SUSPEND_SECS = 300;
CREATE COMPUTE POOL IF NOT EXISTS PSTD_DISK_S_POOL MIN_NODES = 2 MAX_NODES = 2 INSTANCE_FAMILY = CPU_X64_S
  AUTO_RESUME = TRUE INITIALLY_SUSPENDED = TRUE AUTO_SUSPEND_SECS = 300;
CREATE OR REPLACE TASK PSTD_DISK_STOP WAREHOUSE = PSTD_SEARCH_WH
  SCHEDULE = 'USING CRON 22 12 22 12 * UTC'
AS EXECUTE IMMEDIATE $$
BEGIN
  BEGIN ALTER COMPUTE POOL PSTD_BIG_POOL SUSPEND; EXCEPTION WHEN OTHER THEN NULL; END;
  BEGIN ALTER COMPUTE POOL PSTD_DISK_S_POOL SUSPEND; EXCEPTION WHEN OTHER THEN NULL; END;
END;
$$;
ALTER TASK PSTD_DISK_STOP RESUME;
CREATE SERVICE MAIL_INDEX_PUBLISH IN COMPUTE POOL PSTD_BIG_POOL MIN_INSTANCES = 1 MAX_INSTANCES = 1
  FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:13
    command: ["python3", "-u", "/bench/tests/compare_index.py", "publish", "/data", "/stage"]
    env:
      SHARDS: "4500"
      DOCS: "10000"
      THREADS: "28"
      LOAD_THREADS: "32"
      MEMORY_MB: "65536"
      BUILD_ARGS: "--part-text-mib 384"
      PAIR_THREADS: "8"
      COPY_THREADS: "48"
      RUNS: "C:pairs:1:55:0:0,C:pairs:5:120:5:0,C:pairs:10:120:5:0,C:pairs:25:60:5:0,C:pairs:50:60:5:0,B:plain:1:55:0:1600,B:plain:5:120:5:1600,B:plain:10:120:5:1600,B:plain:25:60:5:1600,B:plain:50:60:5:1600,A:plain:1:55:0:0,A:plain:5:120:5:0,A:plain:10:120:5:0,A:plain:25:60:5:0,A:plain:50:60:5:0"
    resources:
      requests: {cpu: 20, memory: 190Gi}
      limits: {cpu: 26, memory: 220Gi}
    volumeMounts:
    - {name: stage, mountPath: /stage}
    - {name: data, mountPath: /data}
  volumes:
  - name: stage
    source: stage
    stageConfig:
      name: "@MAIL_SEARCH.IDX.INDEX_LARGE_PARTS"
      metadataCache: 1h
      resources:
        requests: {cpu: 2, memory: 4Gi}
        limits: {cpu: 8, memory: 8Gi}
  - name: data
    source: block
    size: 600Gi
    blockConfig: {iops: 20000, throughput: 2000, snapshotOnDelete: false}
$$;

-- Part 2: serve it from two volumes.
CREATE SERVICE MAIL_SEARCH.IDX.MAIL_INDEX_DISK_S_FAST IN COMPUTE POOL PSTD_DISK_S_POOL MIN_INSTANCES = 1 MAX_INSTANCES = 1 FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:13
    command: ["python3", "-u", "/bench/tests/compare_index.py", "serve", "/stage", "/disk"]
    env:
      COPY_THREADS: "16"
      RUNS: "C:pairs:1:55:0:0,C:pairs:5:120:5:0,C:pairs:10:120:5:0,C:pairs:25:60:5:0,C:pairs:50:60:5:0,B:plain:1:55:0:1600,B:plain:5:120:5:1600,B:plain:10:120:5:1600,B:plain:25:60:5:1600,B:plain:50:60:5:1600,A:plain:1:55:0:0,A:plain:5:120:5:0,A:plain:10:120:5:0,A:plain:25:60:5:0,A:plain:50:60:5:0"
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
    blockConfig: {iops: 30000, throughput: 1200, snapshotOnDelete: false}
$$;
CREATE SERVICE MAIL_SEARCH.IDX.MAIL_INDEX_DISK_S_SLOW IN COMPUTE POOL PSTD_DISK_S_POOL MIN_INSTANCES = 1 MAX_INSTANCES = 1 FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:13
    command: ["python3", "-u", "/bench/tests/compare_index.py", "serve", "/stage", "/disk"]
    env:
      COPY_THREADS: "16"
      RUNS: "C:pairs:1:55:0:0,C:pairs:5:120:5:0,C:pairs:10:120:5:0,C:pairs:25:60:5:0,C:pairs:50:60:5:0,B:plain:1:55:0:1600,B:plain:5:120:5:1600,B:plain:10:120:5:1600,B:plain:25:60:5:1600,B:plain:50:60:5:1600,A:plain:1:55:0:0,A:plain:5:120:5:0,A:plain:10:120:5:0,A:plain:25:60:5:0,A:plain:50:60:5:0"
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
DROP SERVICE IF EXISTS MAIL_INDEX_DISK_S_FAST FORCE;
DROP SERVICE IF EXISTS MAIL_INDEX_DISK_S_SLOW FORCE;
DROP SERVICE IF EXISTS MAIL_INDEX_PUBLISH FORCE;
DROP COMPUTE POOL IF EXISTS PSTD_DISK_S_POOL;
DROP COMPUTE POOL IF EXISTS PSTD_BIG_POOL;
DROP TASK IF EXISTS PSTD_DISK_STOP;
