-- Append the generator delta from @SOURCE_IN/delta1/ as revision 2 rows next to revision 1,
-- and queue them as run sf-delta-1. DELETE rows keep a head row without children.
USE SCHEMA MAIL_SEARCH.IDX;
USE WAREHOUSE PSTD_SEARCH_WH;

COPY INTO FIELD_HEAD FROM (
  SELECT $1:msg_key::VARCHAR, $1:rev::VARCHAR, $1:source_seq::NUMBER(18,0),
         $1:payload_hash::VARCHAR, $1:scope_id::VARCHAR,
         TO_TIMESTAMP_NTZ($1:sent_us::NUMBER(18,0), 6), $1:subject::VARCHAR,
         $1:visible_participant_rows::NUMBER(9,0), $1:attachment_rows::NUMBER(9,0),
         $1:body_parts::NUMBER(9,0), $1:op::VARCHAR, METADATA$FILENAME
  FROM @SOURCE_IN/delta1/) PATTERN = '.*/head[.]parquet' FILE_FORMAT = (FORMAT_NAME = PQ)
  ON_ERROR = ABORT_STATEMENT;
COPY INTO PARTICIPANT_FEED FROM (
  SELECT $1:msg_key::VARCHAR, $1:rev::VARCHAR, $1:ordinal_no::NUMBER(9,0), $1:role_name::VARCHAR,
         $1:display_name::VARCHAR, $1:address_type::VARCHAR, $1:smtp_exact::VARCHAR,
         $1:domain_ascii::VARCHAR
  FROM @SOURCE_IN/delta1/) PATTERN = '.*/participant[.]parquet' FILE_FORMAT = (FORMAT_NAME = PQ)
  ON_ERROR = ABORT_STATEMENT;
COPY INTO FIELD_ATTACHMENT FROM (
  SELECT $1:msg_key::VARCHAR, $1:rev::VARCHAR, $1:attachment_key::VARCHAR,
         $1:original_basename::VARCHAR, $1:extraction_state::VARCHAR, $1:text_parts::NUMBER(9,0)
  FROM @SOURCE_IN/delta1/) PATTERN = '.*/attachment[.]parquet' FILE_FORMAT = (FORMAT_NAME = PQ)
  ON_ERROR = ABORT_STATEMENT;
COPY INTO FIELD_CHUNK FROM (
  SELECT $1:msg_key::VARCHAR, $1:rev::VARCHAR, $1:source_kind::VARCHAR,
         $1:attachment_key::VARCHAR, $1:part_no::NUMBER(9,0), $1:chunk_text::VARCHAR
  FROM @SOURCE_IN/delta1/) PATTERN = '.*/chunk[.]parquet' FILE_FORMAT = (FORMAT_NAME = PQ)
  ON_ERROR = ABORT_STATEMENT;

INSERT INTO INDEX_OUTBOX SELECT 'sf-delta-1', msg_key, rev, source_op FROM FIELD_HEAD
  WHERE source_file LIKE 'delta1/%';

SELECT op, COUNT(*) rows_, COUNT_IF(h.sent_utc IS NULL) undated
FROM INDEX_OUTBOX o JOIN FIELD_HEAD h USING (msg_key, rev) WHERE o.run_id = 'sf-delta-1' GROUP BY op;
SELECT rev, COUNT(*) FROM FIELD_HEAD GROUP BY rev ORDER BY rev;
