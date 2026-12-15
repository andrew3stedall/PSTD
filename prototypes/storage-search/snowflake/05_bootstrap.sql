-- Once, on empty targets. Adapt these two source views first.
-- Freeze one consistent upstream snapshot and stop changes until capture commits.
-- Run as owner with stop-on-error and rollback on any failure.
USE SCHEMA MAIL_INDEX;
USE WAREHOUSE MAIL_BUILD_WH;
BEGIN TRANSACTION;
INSERT INTO mail_fragment(msg_key,rev,load_id,source_id,part_no,part_count,content)
SELECT msg_key,rev,load_id,source_id,part_no,part_count,content
FROM SOURCE_SNAPSHOT.CHUNKS ORDER BY load_id,msg_key,source_id,part_no;
INSERT INTO mail_head(msg_key,rev,load_id,scope_id,sent_epoch,sender,subject,source_count,fragment_count)
SELECT msg_key,rev,load_id,scope_id,sent_epoch,sender,subject,source_count,fragment_count
FROM SOURCE_SNAPSHOT.EMAILS;
COMMIT;
CALL capture_batch();
SELECT * FROM v_queue;
