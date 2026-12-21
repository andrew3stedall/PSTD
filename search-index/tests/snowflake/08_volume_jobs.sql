-- Block volume comparison: four jobs, one per node, run at the same time (volume.sh).
-- Replace PSTD_REVISION_PLACEHOLDER with the commit the image was built from. Afterwards drop
-- the MAIL_INDEX_VOL_* jobs, which stops their volume charges, and set MAX_NODES back to 1.
USE SCHEMA MAIL_SEARCH.IDX;
ALTER COMPUTE POOL PSTD_SEARCH_POOL SET MAX_NODES = 4;

-- Default settings: 3,000 IOPS, 125 MiB/s.
EXECUTE JOB SERVICE IN COMPUTE POOL PSTD_SEARCH_POOL
  NAME = MAIL_INDEX_VOL_DEFAULT
  ASYNC = TRUE
  FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:5
    command: ["/bin/sh", "/bench/volume.sh"]
    env:
      MANIFEST: a1e7be629b40a89d4a527b84d11d8c66c6feb2775b0bb581958a72652ee3980f
      PSTD_REVISION: PSTD_REVISION_PLACEHOLDER
      RUN: vol-default
    resources:
      requests: {cpu: 4, memory: 16Gi}
      limits: {cpu: 4.5, memory: 20Gi}
    volumeMounts:
    - {name: index, mountPath: /index}
    - {name: results, mountPath: /results}
    - {name: data, mountPath: /data}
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
  - name: data
    source: block
    size: 20Gi
$$;

-- Default IOPS, highest throughput they allow.
EXECUTE JOB SERVICE IN COMPUTE POOL PSTD_SEARCH_POOL
  NAME = MAIL_INDEX_VOL_TPUT
  ASYNC = TRUE
  FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:5
    command: ["/bin/sh", "/bench/volume.sh"]
    env:
      MANIFEST: a1e7be629b40a89d4a527b84d11d8c66c6feb2775b0bb581958a72652ee3980f
      PSTD_REVISION: PSTD_REVISION_PLACEHOLDER
      RUN: vol-tput
    resources:
      requests: {cpu: 4, memory: 16Gi}
      limits: {cpu: 4.5, memory: 20Gi}
    volumeMounts:
    - {name: index, mountPath: /index}
    - {name: results, mountPath: /results}
    - {name: data, mountPath: /data}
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
  - name: data
    source: block
    size: 20Gi
    blockConfig: {iops: 3000, throughput: 750}
$$;

-- Highest settings for 20 GiB on AWS.
EXECUTE JOB SERVICE IN COMPUTE POOL PSTD_SEARCH_POOL
  NAME = MAIL_INDEX_VOL_MAX
  ASYNC = TRUE
  FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:5
    command: ["/bin/sh", "/bench/volume.sh"]
    env:
      MANIFEST: a1e7be629b40a89d4a527b84d11d8c66c6feb2775b0bb581958a72652ee3980f
      PSTD_REVISION: PSTD_REVISION_PLACEHOLDER
      RUN: vol-max
    resources:
      requests: {cpu: 4, memory: 16Gi}
      limits: {cpu: 4.5, memory: 20Gi}
    volumeMounts:
    - {name: index, mountPath: /index}
    - {name: results, mountPath: /results}
    - {name: data, mountPath: /data}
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
  - name: data
    source: block
    size: 20Gi
    blockConfig: {iops: 10000, throughput: 2000}
$$;

-- Four default volumes, packs dealt over them.
EXECUTE JOB SERVICE IN COMPUTE POOL PSTD_SEARCH_POOL
  NAME = MAIL_INDEX_VOL_FOUR
  ASYNC = TRUE
  FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:5
    command: ["/bin/sh", "/bench/volume.sh"]
    env:
      MANIFEST: a1e7be629b40a89d4a527b84d11d8c66c6feb2775b0bb581958a72652ee3980f
      PSTD_REVISION: PSTD_REVISION_PLACEHOLDER
      RUN: vol-four
      SPREAD: /data,/data1,/data2,/data3
    resources:
      requests: {cpu: 4, memory: 16Gi}
      limits: {cpu: 4.5, memory: 20Gi}
    volumeMounts:
    - {name: index, mountPath: /index}
    - {name: results, mountPath: /results}
    - {name: data, mountPath: /data}
    - {name: data1, mountPath: /data1}
    - {name: data2, mountPath: /data2}
    - {name: data3, mountPath: /data3}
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
  - name: data
    source: block
    size: 20Gi
  - name: data1
    source: block
    size: 20Gi
  - name: data2
    source: block
    size: 20Gi
  - name: data3
    source: block
    size: 20Gi
$$;
