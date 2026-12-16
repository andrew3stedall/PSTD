-- Template for ONE sealed upstream change set. Run as loader with stop-on-error.
-- SOURCE_SNAPSHOT.DELTA_HEAD has one row per changed key, including OP
-- ('UPSERT' or 'DELETE') and EXPECTED_REV (NULL only for a new message).
-- DELTA_CHUNKS contains only complete NEW revisions in this delivery.
-- Serialize loaders. On uncertainty check upstream delivery ID before retry.
USE SCHEMA MAIL_INDEX;
EXECUTE IMMEDIATE $$
DECLARE
  bad INTEGER;
  invalid_input EXCEPTION (-20004,'Duplicate key, stale revision or invalid action');
BEGIN
  BEGIN TRANSACTION;
  SELECT COUNT(*) INTO :bad FROM (
    SELECT msg_key FROM SOURCE_SNAPSHOT.DELTA_HEAD GROUP BY msg_key HAVING COUNT(*)<>1
    UNION ALL
    SELECT d.msg_key FROM SOURCE_SNAPSHOT.DELTA_HEAD d
    LEFT JOIN mail_head h ON h.msg_key=d.msg_key
    WHERE NOT EQUAL_NULL(d.expected_rev,h.rev)
       OR d.msg_key IS NULL OR d.op IS NULL OR d.op NOT IN ('UPSERT','DELETE')
       OR (d.op='DELETE' AND h.msg_key IS NULL)
       OR (d.op='UPSERT' AND d.rev=h.rev)
  ) invalid_rows;
  IF (bad>0) THEN RAISE invalid_input; END IF;
  INSERT INTO mail_fragment(msg_key,rev,load_id,source_id,part_no,part_count,content)
    SELECT f.msg_key,f.rev,f.load_id,f.source_id,f.part_no,f.part_count,f.content
    FROM SOURCE_SNAPSHOT.DELTA_CHUNKS f JOIN SOURCE_SNAPSHOT.DELTA_HEAD d
      ON f.msg_key=d.msg_key AND f.rev=d.rev AND f.load_id=d.load_id
    WHERE d.op='UPSERT';
  MERGE INTO mail_head h USING SOURCE_SNAPSHOT.DELTA_HEAD d ON h.msg_key=d.msg_key
    WHEN MATCHED AND d.op='DELETE' THEN DELETE
    WHEN MATCHED THEN UPDATE SET rev=d.rev,load_id=d.load_id,scope_id=d.scope_id,
      sent_epoch=d.sent_epoch,sender=d.sender,subject=d.subject,
      source_count=d.source_count,fragment_count=d.fragment_count
    WHEN NOT MATCHED AND d.op='UPSERT' THEN INSERT
      (msg_key,rev,load_id,scope_id,sent_epoch,sender,subject,source_count,fragment_count)
      VALUES(d.msg_key,d.rev,d.load_id,d.scope_id,d.sent_epoch,d.sender,d.subject,
        d.source_count,d.fragment_count);
  COMMIT;
EXCEPTION
  WHEN OTHER THEN
    ROLLBACK;
    RAISE;
END;
$$;
