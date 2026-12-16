-- Owner runbook. Commands that remove data are deliberately opt-in.
USE SCHEMA MAIL_INDEX;
USE WAREHOUSE MAIL_BUILD_WH;
-- Check current pointer, outstanding change backlog and retention first.
SELECT * FROM current_build;
SELECT * FROM v_queue;
SHOW STREAMS LIKE 'HEAD_CHANGES';
LIST @mail_out;
-- Stage cleanup after verified publication, recovery window and hold check.
-- Use a literal UUID reviewed against EXPORT_FILES. Keep the trailing slash.
-- REMOVE @mail_out/<verified-prefix>/;
-- Keep BUILDS, REVISIONS and EXPORT_FILES for lineage and retry checks.
-- DELETE FROM events WHERE batch IN (SELECT batch FROM builds
--   WHERE state='OLD' AND published<DATEADD('day',-30,CURRENT_TIMESTAMP()));
-- DELETE FROM search_audit WHERE at_time<DATEADD('day',-90,CURRENT_TIMESTAMP());
-- Candidate obsolete revisions only. Verify all retained manifests, backups,
-- source retention and legal holds before removing any fragments.
SELECT r.load_id,COUNT(*) AS retired_versions FROM revisions r
JOIN builds b ON b.batch=r.retired
WHERE b.state='OLD' AND b.published<DATEADD('day',-30,CURRENT_TIMESTAMP())
AND NOT EXISTS (SELECT 1 FROM mail_head h WHERE h.msg_key=r.msg_key AND h.rev=r.rev)
GROUP BY r.load_id;
