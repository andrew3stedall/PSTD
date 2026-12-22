-- One 45M-message index served from a block volume on small nodes (disk_index.py).
-- Build and publish it once on a large node, then start the three small nodes together.
-- PSTD_DISK_STOP is a spending limit that works without the client: replace STOP_CRON with a
-- time a few hours ahead, such as `0,10 19 21 12 * UTC`, and check it with EXECUTE TASK first.
USE SCHEMA MAIL_SEARCH.IDX;
CREATE STAGE IF NOT EXISTS INDEX_LARGE ENCRYPTION = (TYPE = 'SNOWFLAKE_SSE');
CREATE COMPUTE POOL IF NOT EXISTS PSTD_BIG_POOL
  MIN_NODES = 1 MAX_NODES = 1 INSTANCE_FAMILY = HIGHMEM_X64_M
  AUTO_RESUME = TRUE INITIALLY_SUSPENDED = TRUE AUTO_SUSPEND_SECS = 300;
CREATE COMPUTE POOL IF NOT EXISTS PSTD_DISK_M_POOL
  MIN_NODES = 1 MAX_NODES = 1 INSTANCE_FAMILY = CPU_X64_M
  AUTO_RESUME = TRUE INITIALLY_SUSPENDED = TRUE AUTO_SUSPEND_SECS = 300;
CREATE COMPUTE POOL IF NOT EXISTS PSTD_DISK_HM_POOL
  MIN_NODES = 1 MAX_NODES = 1 INSTANCE_FAMILY = HIGHMEM_X64_S
  AUTO_RESUME = TRUE INITIALLY_SUSPENDED = TRUE AUTO_SUSPEND_SECS = 300;
CREATE COMPUTE POOL IF NOT EXISTS PSTD_DISK_SL_POOL
  MIN_NODES = 1 MAX_NODES = 1 INSTANCE_FAMILY = CPU_X64_SL
  AUTO_RESUME = TRUE INITIALLY_SUSPENDED = TRUE AUTO_SUSPEND_SECS = 300;

CREATE OR REPLACE TASK PSTD_DISK_STOP
  WAREHOUSE = PSTD_SEARCH_WH
  SCHEDULE = 'USING CRON STOP_CRON'
AS EXECUTE IMMEDIATE $$
BEGIN
  BEGIN ALTER COMPUTE POOL PSTD_BIG_POOL SUSPEND; EXCEPTION WHEN OTHER THEN NULL; END;
  BEGIN ALTER COMPUTE POOL PSTD_DISK_M_POOL SUSPEND; EXCEPTION WHEN OTHER THEN NULL; END;
  BEGIN ALTER COMPUTE POOL PSTD_DISK_HM_POOL SUSPEND; EXCEPTION WHEN OTHER THEN NULL; END;
  BEGIN ALTER COMPUTE POOL PSTD_DISK_SL_POOL SUSPEND; EXCEPTION WHEN OTHER THEN NULL; END;
END;
$$;
ALTER TASK PSTD_DISK_STOP RESUME;

-- Part 1: build, publish to the stage, and measure the index in memory for comparison.
CREATE SERVICE MAIL_INDEX_PUBLISH
  IN COMPUTE POOL PSTD_BIG_POOL
  MIN_INSTANCES = 1 MAX_INSTANCES = 1
  FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:12
    command: ["python3", "-u", "/bench/tests/disk_index.py", "publish", "/data", "/stage"]
    env:
      SHARDS: "4500"
      DOCS: "10000"
      THREADS: "28"
      LOAD_THREADS: "32"
      MEMORY_MB: "16384"
      COPY_THREADS: "48"
      DEADLINE_S: "7200"
      PHASES: "fast:50:120:5,fast:1:60:5,fast:25:60:5,fast:100:30:5,fast:50:30:0,slow:50:60:5"
      WAKE_PHASES: "fast:50:60:5"
      MEMORY_PHASES: "50:120"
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
      name: "@MAIL_SEARCH.IDX.INDEX_LARGE"
      metadataCache: 1h
      resources:
        requests: {cpu: 2, memory: 4Gi}
        limits: {cpu: 8, memory: 8Gi}
  - name: data
    source: block
    size: 600Gi
    blockConfig: {iops: 20000, throughput: 2000, snapshotOnDelete: false}
$$;

-- Part 2: after `published` appears in the log of part 1. The three services cost 0.91 credits an
-- hour together. Suspend each one when it logs `finished`. The first run had no --preload-mib.
-- The `slow` volume, and MAIL_INDEX_DISK_HM with 10,000 IOPS and 1,000 MiB/s, tested cheaper ones.
CREATE SERVICE MAIL_INDEX_DISK_M
  IN COMPUTE POOL PSTD_DISK_M_POOL
  MIN_INSTANCES = 1 MAX_INSTANCES = 1
  FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:12
    command: ["python3", "-u", "/bench/tests/disk_index.py", "serve", "/stage", "fast=/fast", "slow=/slow"]
    env:
      COPY_THREADS: "32"
      DEADLINE_S: "5400"
      PHASES: "fast:50:120:5,fast:1:60:5,fast:25:60:5,fast:100:30:5,fast:50:30:0,slow:50:60:5"
      WAKE_PHASES: "fast:50:60:5"
      SERVE: "--read-budget-mib 1024 --preload-mib 12000"
    resources:
      requests: {cpu: 4, memory: 18Gi}
      limits: {cpu: 6, memory: 22Gi}
    volumeMounts:
    - {name: stage, mountPath: /stage}
    - {name: fast, mountPath: /fast}
    - {name: slow, mountPath: /slow}
  volumes:
  - name: stage
    source: stage
    stageConfig:
      name: "@MAIL_SEARCH.IDX.INDEX_LARGE"
      metadataCache: 1h
      resources:
        requests: {cpu: 0.5, memory: 2Gi}
        limits: {cpu: 4, memory: 4Gi}
  - name: fast
    source: block
    size: 300Gi
    blockConfig: {iops: 30000, throughput: 1200, snapshotOnDelete: false}
  - name: slow
    source: block
    size: 300Gi
    blockConfig: {iops: 10000, throughput: 500, snapshotOnDelete: false}
$$;

CREATE SERVICE MAIL_INDEX_DISK_HM
  IN COMPUTE POOL PSTD_DISK_HM_POOL
  MIN_INSTANCES = 1 MAX_INSTANCES = 1
  FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:12
    command: ["python3", "-u", "/bench/tests/disk_index.py", "serve", "/stage", "fast=/fast"]
    env:
      COPY_THREADS: "32"
      DEADLINE_S: "5400"
      PHASES: "fast:50:120:5,fast:1:60:5,fast:25:60:5,fast:100:30:5,fast:50:30:0"
      WAKE_PHASES: "fast:50:60:5"
      SERVE: "--read-budget-mib 1024 --preload-mib 32000"
    resources:
      requests: {cpu: 4, memory: 44Gi}
      limits: {cpu: 6, memory: 50Gi}
    volumeMounts:
    - {name: stage, mountPath: /stage}
    - {name: fast, mountPath: /fast}
  volumes:
  - name: stage
    source: stage
    stageConfig:
      name: "@MAIL_SEARCH.IDX.INDEX_LARGE"
      metadataCache: 1h
      resources:
        requests: {cpu: 0.5, memory: 2Gi}
        limits: {cpu: 4, memory: 4Gi}
  - name: fast
    source: block
    size: 300Gi
    blockConfig: {iops: 30000, throughput: 1200, snapshotOnDelete: false}
$$;

CREATE SERVICE MAIL_INDEX_DISK_SL
  IN COMPUTE POOL PSTD_DISK_SL_POOL
  MIN_INSTANCES = 1 MAX_INSTANCES = 1
  FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:12
    command: ["python3", "-u", "/bench/tests/disk_index.py", "serve", "/stage", "fast=/fast"]
    env:
      COPY_THREADS: "32"
      DEADLINE_S: "5400"
      PHASES: "fast:50:120:5,fast:1:60:5,fast:25:60:5,fast:100:30:5,fast:50:30:0"
      WAKE_PHASES: "fast:50:60:5"
      SERVE: "--read-budget-mib 1024 --preload-mib 32000"
    resources:
      requests: {cpu: 11, memory: 44Gi}
      limits: {cpu: 14, memory: 50Gi}
    volumeMounts:
    - {name: stage, mountPath: /stage}
    - {name: fast, mountPath: /fast}
  volumes:
  - name: stage
    source: stage
    stageConfig:
      name: "@MAIL_SEARCH.IDX.INDEX_LARGE"
      metadataCache: 1h
      resources:
        requests: {cpu: 0.5, memory: 2Gi}
        limits: {cpu: 4, memory: 4Gi}
  - name: fast
    source: block
    size: 300Gi
    blockConfig: {iops: 30000, throughput: 1200, snapshotOnDelete: false}
$$;

-- Afterwards: ALTER SERVICE ... SUSPEND and RESUME measures a wake (WAKE_PHASES). Finally
-- DROP SERVICE ... FORCE for each service, then drop the pools and the task. Keep the stage: it holds
-- the index for later tests, and only its owner removes it.
