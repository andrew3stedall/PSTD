-- Once, as dedicated owner. Choose an existing database and empty namespace.
-- Run with stop-on-error. No grants to end users or PUBLIC.
CREATE SCHEMA MAIL_INDEX;
USE SCHEMA MAIL_INDEX;
CREATE WAREHOUSE MAIL_BUILD_WH WAREHOUSE_SIZE='XSMALL'
  AUTO_SUSPEND=60 AUTO_RESUME=TRUE INITIALLY_SUSPENDED=TRUE;
USE WAREHOUSE MAIL_BUILD_WH;

-- Ingestion contract. Map existing physical objects here where possible.
-- Exactly one current version per global key. A scope change also needs a new version.
CREATE TABLE mail_head (
  msg_key VARCHAR NOT NULL, rev VARCHAR NOT NULL, load_id VARCHAR NOT NULL, scope_id VARCHAR NOT NULL,
  sent_epoch NUMBER(18,0) NOT NULL, sender VARCHAR NOT NULL, subject VARCHAR NOT NULL,
  source_count NUMBER(10,0) NOT NULL, fragment_count NUMBER(12,0) NOT NULL
);
-- Append only. No recycled (msg_key,rev), updates or premature deletes.
CREATE TABLE mail_fragment (
  msg_key VARCHAR NOT NULL, rev VARCHAR NOT NULL, load_id VARCHAR NOT NULL, source_id VARCHAR NOT NULL,
  part_no NUMBER(10,0) NOT NULL, part_count NUMBER(10,0) NOT NULL,
  content VARCHAR NOT NULL
);
CREATE STREAM head_changes ON TABLE mail_head;
CREATE FILE FORMAT mail_parquet TYPE=PARQUET COMPRESSION=SNAPPY;
CREATE STAGE mail_out
  URL='azure://<unload-account>.blob.core.windows.net/mail-unload/out/'
  STORAGE_INTEGRATION=MAIL_UNLOAD_INT
  FILE_FORMAT=(FORMAT_NAME='MAIL_PARQUET');

CREATE TABLE builds (
  batch VARCHAR NOT NULL, parent VARCHAR, captured TIMESTAMP_LTZ NOT NULL,
  state VARCHAR NOT NULL, event_count NUMBER NOT NULL, manifest_key VARCHAR,
  manifest_sha256 VARCHAR, export_prefix VARCHAR, live_count NUMBER, published TIMESTAMP_LTZ
);
CREATE TABLE events (
  batch VARCHAR NOT NULL, op VARCHAR NOT NULL, msg_key VARCHAR NOT NULL,
  rev VARCHAR NOT NULL, load_id VARCHAR NOT NULL, scope_id VARCHAR NOT NULL, sent_epoch NUMBER(18,0) NOT NULL,
  sender VARCHAR NOT NULL, subject VARCHAR NOT NULL,
  source_count NUMBER(10,0) NOT NULL, fragment_count NUMBER(12,0) NOT NULL
);
CREATE TABLE revisions (
  msg_key VARCHAR NOT NULL, rev VARCHAR NOT NULL, scope_id VARCHAR NOT NULL,
  load_id VARCHAR NOT NULL, introduced VARCHAR NOT NULL, retired VARCHAR
);
CREATE TABLE export_files (
  batch VARCHAR NOT NULL, prefix VARCHAR NOT NULL, query_id VARCHAR NOT NULL,
  file_path VARCHAR NOT NULL, file_bytes NUMBER NOT NULL, file_rows NUMBER NOT NULL,
  created TIMESTAMP_LTZ DEFAULT CURRENT_TIMESTAMP()
);
CREATE TABLE scope_grant (principal VARCHAR NOT NULL, scope_id VARCHAR NOT NULL);
CREATE TABLE search_audit (
  request_id VARCHAR NOT NULL, at_time TIMESTAMP_LTZ NOT NULL,
  principal_hash VARCHAR NOT NULL, batch VARCHAR, query_kind VARCHAR,
  elapsed_ms NUMBER, range_reads NUMBER, read_bytes NUMBER, outcome VARCHAR
);
CREATE VIEW current_build AS
  SELECT batch,manifest_key,manifest_sha256,live_count,published
  FROM builds WHERE state='LIVE';

-- Single writer. Capture only after the previous generation has been delivered.
CREATE PROCEDURE capture_batch() RETURNS VARCHAR LANGUAGE SQL EXECUTE AS OWNER
AS
$$
DECLARE
  run_id VARCHAR DEFAULT UUID_STRING();
  pending_count INTEGER;
  n INTEGER DEFAULT 0;
BEGIN
  BEGIN TRANSACTION;
  SELECT COUNT(*) INTO :pending_count FROM builds WHERE state='READY';
  IF (pending_count=0) THEN
    INSERT INTO events
      SELECT :run_id,METADATA$ACTION,msg_key,rev,load_id,scope_id,sent_epoch,sender,subject,
             source_count,fragment_count FROM head_changes;
    n := SQLROWCOUNT;
    IF (n>0) THEN
      INSERT INTO builds(batch,parent,captured,state,event_count)
        SELECT :run_id,MAX(batch),CURRENT_TIMESTAMP(),'READY',:n FROM current_build;
    END IF;
  END IF;
  COMMIT;
  RETURN IFF(n>0,run_id,NULL);
EXCEPTION
  WHEN OTHER THEN
    ROLLBACK;
    RAISE;
END;
$$;
CREATE TASK capture_changes WAREHOUSE=MAIL_BUILD_WH SCHEDULE='5 MINUTE'
  WHEN SYSTEM$STREAM_HAS_DATA('HEAD_CHANGES')
AS CALL capture_batch();
-- Starts suspended. Bootstrap instructions in README.
