-- Upstream tables named by export.sql, filled from the generator's Parquet on @SOURCE_IN.
-- The generator writes the contract layout, so this load is the inverse of the export.
USE SCHEMA MAIL_SEARCH.IDX;
USE WAREHOUSE PSTD_SEARCH_WH;

CREATE OR REPLACE TABLE FIELD_HEAD (
  msg_key VARCHAR NOT NULL, rev VARCHAR NOT NULL, source_seq NUMBER(18,0) NOT NULL,
  payload_hash VARCHAR NOT NULL, scope_id VARCHAR NOT NULL, sent_utc TIMESTAMP_NTZ(9),
  subject VARCHAR, visible_participant_rows NUMBER(9,0) NOT NULL,
  attachment_rows NUMBER(9,0) NOT NULL, body_parts NUMBER(9,0) NOT NULL,
  source_op VARCHAR NOT NULL, source_file VARCHAR NOT NULL);
CREATE OR REPLACE TABLE PARTICIPANT_FEED (
  msg_key VARCHAR NOT NULL, rev VARCHAR NOT NULL, ordinal_no NUMBER(9,0) NOT NULL,
  role_name VARCHAR NOT NULL, display_name VARCHAR, address_type VARCHAR,
  smtp_exact VARCHAR, domain_ascii VARCHAR);
CREATE OR REPLACE TABLE FIELD_ATTACHMENT (
  msg_key VARCHAR NOT NULL, rev VARCHAR NOT NULL, attachment_key VARCHAR NOT NULL,
  original_basename VARCHAR, extraction_state VARCHAR NOT NULL, text_parts NUMBER(9,0) NOT NULL);
CREATE OR REPLACE TABLE FIELD_CHUNK (
  msg_key VARCHAR NOT NULL, rev VARCHAR NOT NULL, source_kind VARCHAR NOT NULL,
  attachment_key VARCHAR, part_no NUMBER(9,0) NOT NULL, chunk_text VARCHAR NOT NULL);
CREATE OR REPLACE TABLE INDEX_OUTBOX (
  run_id VARCHAR NOT NULL, msg_key VARCHAR NOT NULL, rev VARCHAR NOT NULL, op VARCHAR NOT NULL);

COPY INTO FIELD_HEAD FROM (
  SELECT $1:msg_key::VARCHAR, $1:rev::VARCHAR, $1:source_seq::NUMBER(18,0),
         $1:payload_hash::VARCHAR, $1:scope_id::VARCHAR,
         TO_TIMESTAMP_NTZ($1:sent_us::NUMBER(18,0), 6), $1:subject::VARCHAR,
         $1:visible_participant_rows::NUMBER(9,0), $1:attachment_rows::NUMBER(9,0),
         $1:body_parts::NUMBER(9,0), $1:op::VARCHAR, METADATA$FILENAME
  FROM @SOURCE_IN) PATTERN = '.*/head[.]parquet' FILE_FORMAT = (FORMAT_NAME = PQ)
  ON_ERROR = ABORT_STATEMENT;
COPY INTO PARTICIPANT_FEED FROM (
  SELECT $1:msg_key::VARCHAR, $1:rev::VARCHAR, $1:ordinal_no::NUMBER(9,0), $1:role_name::VARCHAR,
         $1:display_name::VARCHAR, $1:address_type::VARCHAR, $1:smtp_exact::VARCHAR,
         $1:domain_ascii::VARCHAR
  FROM @SOURCE_IN) PATTERN = '.*/participant[.]parquet' FILE_FORMAT = (FORMAT_NAME = PQ)
  ON_ERROR = ABORT_STATEMENT;
COPY INTO FIELD_ATTACHMENT FROM (
  SELECT $1:msg_key::VARCHAR, $1:rev::VARCHAR, $1:attachment_key::VARCHAR,
         $1:original_basename::VARCHAR, $1:extraction_state::VARCHAR, $1:text_parts::NUMBER(9,0)
  FROM @SOURCE_IN) PATTERN = '.*/attachment[.]parquet' FILE_FORMAT = (FORMAT_NAME = PQ)
  ON_ERROR = ABORT_STATEMENT;
COPY INTO FIELD_CHUNK FROM (
  SELECT $1:msg_key::VARCHAR, $1:rev::VARCHAR, $1:source_kind::VARCHAR,
         $1:attachment_key::VARCHAR, $1:part_no::NUMBER(9,0), $1:chunk_text::VARCHAR
  FROM @SOURCE_IN) PATTERN = '.*/chunk[.]parquet' FILE_FORMAT = (FORMAT_NAME = PQ)
  ON_ERROR = ABORT_STATEMENT;

-- One outbox row per message for a bootstrap run.
INSERT INTO INDEX_OUTBOX SELECT 'sf-rt-1', msg_key, rev, source_op FROM FIELD_HEAD;

SELECT (SELECT COUNT(*) FROM FIELD_HEAD) head, (SELECT COUNT(DISTINCT msg_key) FROM FIELD_HEAD) keys,
       (SELECT COUNT(*) FROM PARTICIPANT_FEED) participant,
       (SELECT COUNT(*) FROM FIELD_ATTACHMENT) attachment, (SELECT COUNT(*) FROM FIELD_CHUNK) chunk,
       (SELECT COUNT(*) FROM INDEX_OUTBOX) outbox,
       (SELECT COUNT(*) FROM FIELD_HEAD WHERE sent_utc IS NULL) null_sent;
