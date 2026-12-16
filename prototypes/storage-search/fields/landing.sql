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
-- Populate independently from producer receipts or scheduled stage inventory.
-- Canonicalise paths to METADATA$FILENAME. Expected content key must use
-- Snowflake's algorithm, otherwise leave NULL and verify source hashes separately.
CREATE TABLE file_ledger (
 src_path VARCHAR NOT NULL, expected_rows NUMBER, expected_key VARCHAR,
 committed_at TIMESTAMP_LTZ NOT NULL, reconciled_at TIMESTAMP_LTZ
);
CREATE VIEW file_exceptions AS
WITH pending AS (
 SELECT * FROM file_ledger WHERE reconciled_at IS NULL
 AND committed_at < DATEADD('minute',-5,CURRENT_TIMESTAMP())
), actual AS (
 SELECT src_path,COUNT(*) AS loaded_rows,COUNT(DISTINCT file_key) AS versions,
        MIN(file_key) AS observed_key,COUNT(DISTINCT row_no) AS distinct_rows
 FROM raw_mail WHERE src_path IN (SELECT src_path FROM pending)
 GROUP BY src_path
)
SELECT p.src_path,p.expected_rows,a.loaded_rows,a.observed_key,
 CASE WHEN a.src_path IS NULL THEN 'MISSING_OR_REJECTED'
      WHEN a.versions<>1 OR a.loaded_rows<>a.distinct_rows THEN 'REUSE_OR_REPLAY'
      WHEN p.expected_key IS NOT NULL AND p.expected_key<>a.observed_key THEN 'KEY_MISMATCH'
      WHEN p.expected_rows IS NULL THEN 'VERIFY_MANIFEST'
      ELSE 'COUNT_MISMATCH' END AS reason
FROM pending p LEFT JOIN actual a ON p.src_path=a.src_path
WHERE a.src_path IS NULL OR a.versions<>1 OR a.loaded_rows<>a.distinct_rows
   OR p.expected_key<>a.observed_key OR p.expected_rows IS NULL
   OR p.expected_rows<>a.loaded_rows;
