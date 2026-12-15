USE SCHEMA MAIL_INDEX;
-- A DELETE carries only the old identity downstream. INSERT carries the full revision.
CREATE VIEW v_export AS
SELECT e.batch,e.op,e.msg_key,e.rev,e.load_id,e.scope_id,e.sent_epoch,
       IFF(e.op='INSERT',e.sender,NULL) AS sender,
       IFF(e.op='INSERT',e.subject,NULL) AS subject,
       e.source_count,e.fragment_count,
       f.source_id,f.part_no,f.part_count,f.content,
       MOD(BITAND(HASH(e.msg_key),2147483647),256) AS lane
FROM events e LEFT JOIN mail_fragment f
 ON e.op='INSERT' AND e.msg_key=f.msg_key AND e.rev=f.rev AND e.load_id=f.load_id;

-- Evaluate only for READY batches against the current revision ledger.
CREATE VIEW v_errors AS
WITH per_source AS (
  SELECT batch,msg_key,rev,source_id,COUNT(*) AS n,
         COUNT(DISTINCT part_no) AS unique_n, MIN(part_no) AS lo, MAX(part_no) AS hi,
         MIN(part_count) AS cmin,MAX(part_count) AS cmax
  FROM v_export WHERE op='INSERT' AND source_id IS NOT NULL
  GROUP BY batch,msg_key,rev,source_id
), totals AS (
  SELECT batch,msg_key,rev,COUNT(*) AS sources,SUM(n) AS fragments,
         SUM(CASE WHEN source_id='' OR lo<>0 OR hi<>n-1 OR unique_n<>n
                   OR cmin<>n OR cmax<>n THEN 1 ELSE 0 END) AS bad
  FROM per_source GROUP BY batch,msg_key,rev
)
SELECT e.batch,e.msg_key,'coverage' AS problem FROM events e
LEFT JOIN totals t ON e.batch=t.batch AND e.msg_key=t.msg_key AND e.rev=t.rev
WHERE e.op='INSERT' AND (e.source_count<>COALESCE(t.sources,0)
  OR e.fragment_count<>COALESCE(t.fragments,0) OR COALESCE(t.bad,0)<>0
  OR e.scope_id='' OR e.msg_key='' OR e.rev='')
UNION ALL
SELECT batch,msg_key,'duplicate action' FROM events
GROUP BY batch,msg_key,op HAVING COUNT(*)>1
UNION ALL
SELECT batch,msg_key,'reused revision' FROM events
GROUP BY batch,msg_key,rev HAVING COUNT(*)>1
UNION ALL
SELECT e.batch,e.msg_key,'unknown parent' FROM events e
LEFT JOIN revisions r ON r.msg_key=e.msg_key AND r.rev=e.rev
 AND r.scope_id=e.scope_id AND r.load_id=e.load_id AND r.retired IS NULL
WHERE e.op='DELETE' AND r.msg_key IS NULL
UNION ALL
SELECT e.batch,e.msg_key,'existing key or revision' FROM events e
JOIN revisions r ON r.msg_key=e.msg_key
LEFT JOIN events d ON d.batch=e.batch AND d.msg_key=e.msg_key
 AND d.op='DELETE' AND d.rev=r.rev
WHERE e.op='INSERT' AND (r.rev=e.rev OR (r.retired IS NULL AND d.msg_key IS NULL));

CREATE VIEW v_queue AS
SELECT batch,parent,captured,event_count,
       DATEDIFF('minute',captured,CURRENT_TIMESTAMP()) AS age_minutes
FROM builds WHERE state='READY';

-- Optional direct Snowflake reads under each actual user's identity only.
CREATE SECURE VIEW visible_head AS
SELECT h.* FROM mail_head h WHERE EXISTS (
 SELECT 1 FROM scope_grant g WHERE g.scope_id=h.scope_id AND g.principal=CURRENT_USER()
);
CREATE SECURE VIEW visible_fragment AS
SELECT f.* FROM mail_fragment f JOIN visible_head h
 ON f.msg_key=h.msg_key AND f.rev=h.rev AND f.load_id=h.load_id;
