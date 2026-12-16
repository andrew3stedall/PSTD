-- Trusted operator with owner rights. Keep same session through acceptance.
USE SCHEMA MAIL_SEARCH.IDX;
USE WAREHOUSE MAIL_IMPORT_WH;
LIST @SOURCE_DB.LANDING.MAIL/ready/ PATTERN='.*[.]ndjson([.]gz)?$';
-- Replace sample path with explicit selected names relative to ready/.
SET batch=UUID_STRING();
SET fence=(SELECT intake_epoch FROM CONTROL);
CREATE TEMP TABLE pending_mail LIKE RAW_MAIL;
COPY INTO pending_mail FROM
 (SELECT $batch,METADATA$FILENAME,METADATA$FILE_CONTENT_KEY,METADATA$FILE_ROW_NUMBER,t.$1
 FROM @SOURCE_DB.LANDING.MAIL/ready/ t)
 FILES=('REPLACE_ME.ndjson') FILE_FORMAT=(FORMAT_NAME='NDJSON') ON_ERROR=ABORT_STATEMENT;
SELECT p.path,p.file_key,COUNT(*) AS records,COUNT_IF(NOT IS_OBJECT(p.payload)) AS invalid,
 MAX(l.run_id) AS prior_run FROM pending_mail p LEFT JOIN FILE_LEDGER l ON l.path=p.path
 GROUP BY p.path,p.file_key;
SELECT $batch;
-- Populate independently from trusted delivery receipts before 04.
CREATE TEMP TABLE expected_files(path VARCHAR NOT NULL,file_key VARCHAR NOT NULL,n NUMBER NOT NULL);
