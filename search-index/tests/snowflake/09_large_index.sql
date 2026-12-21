-- One 45M-message index on one HIGHMEM_X64_M node (large_index.py). The node costs 1.11 credits an
-- hour, and the volume is billed until the service is dropped.
-- PSTD_BIG_POOL_STOP is a spending limit that works without the client: replace STOP_CRON with a
-- time a few hours ahead, such as `0,10 11 21 12 * UTC`, and check it with EXECUTE TASK first.
USE SCHEMA MAIL_SEARCH.IDX;
CREATE COMPUTE POOL IF NOT EXISTS PSTD_BIG_POOL
  MIN_NODES = 1 MAX_NODES = 1 INSTANCE_FAMILY = HIGHMEM_X64_M
  AUTO_RESUME = TRUE INITIALLY_SUSPENDED = TRUE AUTO_SUSPEND_SECS = 300;

CREATE OR REPLACE TASK PSTD_BIG_POOL_STOP
  WAREHOUSE = PSTD_SEARCH_WH
  SCHEDULE = 'USING CRON STOP_CRON'
AS ALTER COMPUTE POOL PSTD_BIG_POOL SUSPEND;
ALTER TASK PSTD_BIG_POOL_STOP RESUME;

CREATE SERVICE MAIL_INDEX_LARGE
  IN COMPUTE POOL PSTD_BIG_POOL
  MIN_INSTANCES = 1 MAX_INSTANCES = 1
  FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:7
    command: ["python3", "-u", "/bench/tests/large_index.py", "/data"]
    env:
      SHARDS: "4500"
      DOCS: "10000"
      THREADS: "28"
      LOAD_THREADS: "32"
      MEMORY_MB: "16384"
      DEADLINE_S: "9000"
      RATES: "50:120,100:60,200:30"
      WHILE_LOADING_S: "120"
      READ_BUDGET_MIB: "1024"
    resources:
      requests: {cpu: 24, memory: 200Gi}
      limits: {cpu: 28, memory: 230Gi}
    volumeMounts:
    - {name: data, mountPath: /data}
  volumes:
  - name: data
    source: block
    size: 600Gi
    blockConfig: {iops: 20000, throughput: 2000, snapshotOnDelete: false}
$$;

-- Afterwards: ALTER SERVICE MAIL_INDEX_LARGE SUSPEND, wait for the pool to suspend, then RESUME to
-- measure a wake. Finally DROP SERVICE ... FORCE, DROP COMPUTE POOL and DROP TASK.
