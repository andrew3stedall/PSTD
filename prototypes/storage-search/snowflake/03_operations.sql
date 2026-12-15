-- Read-only checks. Run in the chosen database.
USE SCHEMA MAIL_INDEX;
USE WAREHOUSE MAIL_BUILD_WH;
SHOW STREAMS LIKE 'HEAD_CHANGES';
SHOW TASKS LIKE 'CAPTURE_CHANGES';
SELECT * FROM v_queue;
SELECT * FROM current_build;
SELECT batch,problem,COUNT(*) AS failures FROM v_errors
WHERE batch IN (SELECT batch FROM v_queue) GROUP BY batch,problem;
SELECT batch,op,COUNT(*) AS images,
       SUM(IFF(op='INSERT',GREATEST(fragment_count,1),1)) AS expected_export_rows
FROM events WHERE batch IN (SELECT batch FROM v_queue) GROUP BY batch,op;
SELECT query_kind, outcome,COUNT(*) AS requests,
       APPROX_PERCENTILE(elapsed_ms,0.95) AS p95_ms,
       APPROX_PERCENTILE(elapsed_ms,0.99) AS p99_ms,
       AVG(range_reads) AS avg_reads,AVG(read_bytes) AS avg_bytes
FROM search_audit WHERE at_time>=DATEADD('hour',-24,CURRENT_TIMESTAMP())
GROUP BY query_kind,outcome;
