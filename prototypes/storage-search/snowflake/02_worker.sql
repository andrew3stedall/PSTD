USE SCHEMA MAIL_INDEX;
-- Fresh random prefix every time, even after failed COPY. Builder downloads
-- only after the call succeeds. Lane is opaque, never put email data in paths.
CREATE PROCEDURE export_ready(wanted VARCHAR)
RETURNS VARCHAR LANGUAGE SQL EXECUTE AS OWNER
AS
$$
DECLARE
  valid_count INTEGER;
  invalid_batch EXCEPTION (-20001, 'Unknown, invalid or incomplete batch');
  prefix VARCHAR DEFAULT UUID_STRING();
  cmd VARCHAR;
  qid VARCHAR;
  partition_clause VARCHAR;
BEGIN
  SELECT COUNT(*) INTO :valid_count FROM builds b
    WHERE b.batch=:wanted AND b.state='READY'
      AND b.event_count=(SELECT COUNT(*) FROM events WHERE batch=:wanted)
      AND NOT EXISTS (SELECT 1 FROM v_errors WHERE batch=:wanted);
  IF (valid_count<>1) THEN RAISE invalid_batch; END IF;
  SELECT IFF(event_count>=1000000,' PARTITION BY (TO_VARCHAR(lane)) ',' ')
    INTO :partition_clause FROM builds WHERE batch=:wanted;
  cmd := 'COPY INTO @MAIL_OUT/' || prefix ||
   '/ FROM (SELECT * FROM V_EXPORT WHERE batch=?)' || partition_clause ||
   'FILE_FORMAT=(FORMAT_NAME=MAIL_PARQUET) MAX_FILE_SIZE=134217728 ' ||
   'INCLUDE_QUERY_ID=TRUE DETAILED_OUTPUT=TRUE HEADER=TRUE';
  EXECUTE IMMEDIATE :cmd USING (wanted);
  qid := SQLID;
  INSERT INTO export_files(batch,prefix,query_id,file_path,file_bytes,file_rows)
    SELECT :wanted,:prefix,:qid,f.* FROM TABLE(RESULT_SCAN(:qid)) f;
  RETURN prefix;
END;
$$;

-- Trusted publisher only. Manifest paths are immutable relative keys.
CREATE PROCEDURE publish_build(wanted VARCHAR, expected_parent VARCHAR,
  attempt VARCHAR, object_key VARCHAR, digest VARCHAR, verified_rows NUMBER, verified_live NUMBER)
RETURNS VARCHAR LANGUAGE SQL EXECUTE AS OWNER
AS
$$
DECLARE
  wrong_state EXCEPTION (-20002,'Invalid publication or stale parent');
  n INTEGER;
  old_n INTEGER;
  expected_rows NUMBER;
  delta NUMBER;
BEGIN
  BEGIN TRANSACTION;
  SELECT COUNT(*) INTO :n FROM builds WHERE state='LIVE' AND batch=:wanted
    AND manifest_key=:object_key AND manifest_sha256=:digest AND export_prefix=:attempt
    AND EQUAL_NULL(parent,:expected_parent) AND live_count=:verified_live
    AND :verified_rows=(SELECT SUM(file_rows) FROM export_files
                       WHERE batch=:wanted AND prefix=:attempt);
  IF (n=1) THEN
    COMMIT;
    RETURN wanted;
  END IF;
  SELECT SUM(IFF(op='INSERT',GREATEST(fragment_count,1),1)),
         SUM(IFF(op='INSERT',1,-1)) INTO :expected_rows,:delta
    FROM events WHERE batch=:wanted;
  SELECT COUNT(*) INTO :n FROM builds b
    WHERE b.batch=:wanted AND b.state='READY'
      AND b.event_count=(SELECT COUNT(*) FROM events WHERE batch=:wanted)
      AND (SELECT COUNT(*) FROM current_build)=IFF(:expected_parent IS NULL,0,1)
      AND (SELECT SUM(file_rows) FROM export_files WHERE batch=:wanted AND prefix=:attempt)=:verified_rows
      AND EQUAL_NULL(b.parent,:expected_parent)
      AND EQUAL_NULL(b.parent,(SELECT MAX(batch) FROM current_build))
      AND :verified_live=COALESCE((SELECT MAX(live_count) FROM current_build),0)+:delta
      AND :expected_rows=:verified_rows AND :verified_live>=0
      AND :object_key='manifests/' || :wanted || '/' || :digest || '.json'
      AND REGEXP_LIKE(:digest,'[0-9a-f]{64}')
      AND NOT EXISTS (SELECT 1 FROM v_errors WHERE batch=:wanted);
  IF (n<>1) THEN RAISE wrong_state; END IF;
  UPDATE builds SET state='OLD' WHERE state='LIVE' AND batch=:expected_parent;
  old_n := SQLROWCOUNT;
  IF (old_n<>IFF(expected_parent IS NULL,0,1)) THEN RAISE wrong_state; END IF;
  UPDATE revisions SET retired=:wanted FROM events e
    WHERE e.batch=:wanted AND e.op='DELETE' AND revisions.msg_key=e.msg_key
    AND revisions.rev=e.rev AND revisions.retired IS NULL;
  INSERT INTO revisions(msg_key,rev,scope_id,load_id,introduced)
    SELECT msg_key,rev,scope_id,load_id,:wanted FROM events
    WHERE batch=:wanted AND op='INSERT';
  UPDATE builds SET state='LIVE',export_prefix=:attempt,manifest_key=:object_key,manifest_sha256=:digest,
    live_count=:verified_live,published=CURRENT_TIMESTAMP()
    WHERE batch=:wanted AND state='READY';
  n := SQLROWCOUNT;
  IF (n<>1) THEN RAISE wrong_state; END IF;
  COMMIT;
  RETURN wanted;
EXCEPTION
  WHEN OTHER THEN
    ROLLBACK;
    RAISE;
END;
$$;
