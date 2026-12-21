-- Long-running search service: hydrates the generation from @INDEX_ACTIVE onto a block volume
-- at start, serves it, and exposes the line protocol on private TCP endpoint 7000.
USE SCHEMA MAIL_SEARCH.IDX;
ALTER COMPUTE POOL PSTD_SEARCH_POOL SET MAX_NODES = 2;
CREATE SERVICE IF NOT EXISTS MAIL_INDEX_SVC
  IN COMPUTE POOL PSTD_SEARCH_POOL
  MIN_INSTANCES = 1 MAX_INSTANCES = 1
  FROM SPECIFICATION $$
spec:
  containers:
  - name: server
    image: /mail_search/idx/bench_images/mail-index-bench:4
    command: ["/bin/sh", "/bench/serve.sh"]
    env:
      MANIFEST: a1e7be629b40a89d4a527b84d11d8c66c6feb2775b0bb581958a72652ee3980f
      TOKEN: load-reader
      SCOPES: scope-0,scope-1,scope-2,scope-3,scope-4
    resources:
      requests: {cpu: 4, memory: 16Gi}
      limits: {cpu: 4.5, memory: 20Gi}
    volumeMounts:
    - {name: index, mountPath: /index}
    - {name: data, mountPath: /data}
  endpoints:
  - name: search
    port: 7000
    protocol: TCP
    public: false
  volumes:
  - name: index
    source: stage
    stageConfig:
      name: "@MAIL_SEARCH.IDX.INDEX_ACTIVE"
      metadataCache: 1h
      resources:
        requests: {cpu: 0.5, memory: 1Gi}
        limits: {cpu: 1.0, memory: 2Gi}
  - name: data
    source: block
    size: 20Gi
$$;
DESCRIBE SERVICE MAIL_INDEX_SVC;
