-- One load-test job on PSTD_SEARCH_POOL: run.sh hydrates the generation to node-local disk,
-- then runs service_load.py on it. Results land in @INDEX_BUILD/spcs-results/<RUN>/.
USE SCHEMA MAIL_SEARCH.IDX;
EXECUTE JOB SERVICE IN COMPUTE POOL PSTD_SEARCH_POOL
  NAME = MAIL_INDEX_LOAD_2
  ASYNC = TRUE
  FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:3
    env:
      MANIFEST: a1e7be629b40a89d4a527b84d11d8c66c6feb2775b0bb581958a72652ee3980f
      PSTD_REVISION: f7215f1
      RUN: load-2
      CLIENTS: "1,4,16,64"
    resources:
      requests: {cpu: 4, memory: 16Gi}
      limits: {cpu: 4.5, memory: 20Gi}
    volumeMounts:
    - {name: index, mountPath: /index}
    - {name: results, mountPath: /results}
  volumes:
  - name: index
    source: stage
    stageConfig:
      name: "@MAIL_SEARCH.IDX.INDEX_ACTIVE"
      metadataCache: 1h
      resources:
        requests: {cpu: 0.35, memory: 1Gi}
        limits: {cpu: 1.0, memory: 2Gi}
  - name: results
    source: stage
    stageConfig:
      name: "@MAIL_SEARCH.IDX.INDEX_BUILD/spcs-results"
$$;
