-- Stage-mount read probe: the GA stage volume (/index) and the deprecated one (/index1).
USE SCHEMA MAIL_SEARCH.IDX;
EXECUTE JOB SERVICE IN COMPUTE POOL PSTD_SEARCH_POOL
  NAME = MAIL_INDEX_PROBE_1
  ASYNC = TRUE
  FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:2
    command: ["/bin/sh", "/bench/probe.sh"]
    env:
      MANIFEST: a1e7be629b40a89d4a527b84d11d8c66c6feb2775b0bb581958a72652ee3980f
      RUN: probe-1
      PROBE_DIRS: "/index /index1"
    resources:
      requests: {cpu: 3, memory: 12Gi}
      limits: {cpu: 3.5, memory: 16Gi}
    volumeMounts:
    - {name: index, mountPath: /index}
    - {name: index1, mountPath: /index1}
    - {name: results, mountPath: /results}
  volumes:
  - name: index
    source: stage
    stageConfig:
      name: "@MAIL_SEARCH.IDX.INDEX_ACTIVE"
      metadataCache: 1h
      resources:
        requests: {cpu: 0.5, memory: 1Gi}
        limits: {cpu: 2.0, memory: 2Gi}
  - name: index1
    source: "@MAIL_SEARCH.IDX.INDEX_ACTIVE"
  - name: results
    source: stage
    stageConfig:
      name: "@MAIL_SEARCH.IDX.INDEX_BUILD/spcs-results"
$$;
