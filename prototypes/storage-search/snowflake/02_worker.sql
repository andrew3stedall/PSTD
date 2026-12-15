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
BEGIN
  SELECT COUNT(*) INTO :valid_count FROM builds b
    WHERE b.batch=:wanted AND b.state='READY'
      AND b.event_count=(SELECT COUNT(*) FROM events WHERE batch=:wanted)
      AND NOT EXISTS (SELECT 1 FROM v_errors WHERE batch=:wanted);
  IF (valid_count<>1) THEN RAISE invalid_batch; END IF;
  cmd := 'COPY INTO @MAIL_OUT/' || prefix ||
   '/ FROM (SELECT * FROM V_EXPORT WHERE batch=?) PARTITION BY (TO_VARCHAR(lane)) ' ||
   'FILE_FORMAT=(FORMAT_NAME=MAIL_PARQUET) MAX_FILE_SIZE=134217728 ' ||
   'INCLUDE_QUERY_ID=TRUE DETAILED_OUTPUT=TRUE';
  EXECUTE IMMEDIATE :cmd USING (wanted);
  RETURN prefix;
END;
$$;

-- Trusted publisher only. Manifest paths are immutable relative keys.
CREATE PROCEDURE publish_build(wanted VARCHAR, expected_parent VARCHAR,
  object_key VARCHAR, digest VARCHAR, verified_rows NUMBER, verified_live NUMBER)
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
  SELECT SUM(IFF(op='INSERT',GREATEST(fragment_count,1),1)),
         SUM(IFF(op='INSERT',1,-1)) INTO :expected_rows,:delta
    FROM events WHERE batch=:wanted;
  SELECT COUNT(*) INTO :n FROM builds b
    WHERE b.batch=:wanted AND b.state='READY'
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
  UPDATE builds SET state='LIVE',manifest_key=:object_key,manifest_sha256=:digest,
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
