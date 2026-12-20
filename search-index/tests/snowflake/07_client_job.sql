-- Client job on a second node: replays the 380-query mix against MAIL_INDEX_SVC over TCP.
-- Set HOST to the dns_name from DESCRIBE SERVICE MAIL_INDEX_SVC.
USE SCHEMA MAIL_SEARCH.IDX;
EXECUTE JOB SERVICE IN COMPUTE POOL PSTD_SEARCH_POOL
  NAME = MAIL_INDEX_CLIENT_1
  ASYNC = TRUE
  FROM SPECIFICATION $$
spec:
  containers:
  - name: client
    image: /mail_search/idx/bench_images/mail-index-bench:4
    command: ["/bin/sh", "/bench/remote.sh"]
    env:
      HOST: HOST_PLACEHOLDER
      MANIFEST: a1e7be629b40a89d4a527b84d11d8c66c6feb2775b0bb581958a72652ee3980f
      RUN: service-1
      CLIENTS: "1,4,16,64"
    resources:
      requests: {cpu: 4, memory: 8Gi}
      limits: {cpu: 5, memory: 12Gi}
    volumeMounts:
    - {name: results, mountPath: /results}
  volumes:
  - name: results
    source: stage
    stageConfig:
      name: "@MAIL_SEARCH.IDX.INDEX_BUILD/spcs-results"
$$;
