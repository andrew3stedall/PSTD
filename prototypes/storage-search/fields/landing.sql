-- Design template in a new schema. Replace SOURCE_DB.LANDING.MAIL and ready/
-- with the actual existing external stage and final path. Choose ONE pipe mode.
CREATE FILE FORMAT mail_ndjson TYPE=JSON COMPRESSION=AUTO MULTI_LINE=FALSE;
CREATE TABLE raw_mail (
  payload VARIANT, src_path VARCHAR, file_key VARCHAR, row_no NUMBER,
  scan_started TIMESTAMP_LTZ, file_modified TIMESTAMP_NTZ
);
CREATE STREAM raw_arrivals ON TABLE raw_mail APPEND_ONLY=TRUE;
-- Keep raw rows immutable until all consumers and replay windows clear.
CREATE TABLE mail_inbox (
  src_path VARCHAR, file_key VARCHAR, row_no NUMBER, scan_started TIMESTAMP_LTZ,
  state VARCHAR DEFAULT 'NEW', enqueued TIMESTAMP_LTZ DEFAULT CURRENT_TIMESTAMP()
);
CREATE TASK enqueue_mail
  WHEN SYSTEM$STREAM_HAS_DATA('RAW_ARRIVALS')
AS INSERT INTO mail_inbox(src_path,file_key,row_no,scan_started)
   SELECT src_path,file_key,row_no,scan_started FROM raw_arrivals;
-- A. Producer calls Snowpipe insertFiles with paths relative to ready/.
-- B. For Azure notifications, replace AUTO_INGEST=FALSE with
-- AUTO_INGEST=TRUE INTEGRATION='MAIL_EVENTS' after notification setup.
CREATE PIPE mail_pipe AUTO_INGEST=FALSE AS
 COPY INTO raw_mail(payload,src_path,file_key,row_no,scan_started,file_modified)
 FROM (SELECT t.$1,METADATA$FILENAME,METADATA$FILE_CONTENT_KEY,
              METADATA$FILE_ROW_NUMBER,METADATA$START_SCAN_TIME,
              METADATA$FILE_LAST_MODIFIED
       FROM @SOURCE_DB.LANDING.MAIL/ready/ t)
 FILE_FORMAT=(FORMAT_NAME='MAIL_NDJSON')
 PATTERN='.*[.]ndjson([.]gz)?$' ON_ERROR=SKIP_FILE;

-- After privileges, monitoring and downstream consumers are ready:
-- ALTER TASK enqueue_mail RESUME;
SELECT SYSTEM$PIPE_STATUS('MAIL_PIPE');
SELECT file_name,status,row_count,error_count FROM TABLE(
 INFORMATION_SCHEMA.COPY_HISTORY(TABLE_NAME=>'RAW_MAIL',START_TIME=>DATEADD('hour',-24,CURRENT_TIMESTAMP())));
SELECT state,COUNT(*),MIN(enqueued) FROM mail_inbox GROUP BY state;
