USE SCHEMA MAIL_SEARCH.IDX;
CREATE FILE FORMAT NDJSON TYPE=JSON MULTI_LINE=FALSE COMPRESSION=AUTO;
CREATE STAGE INDEX_BUILD ENCRYPTION=(TYPE='SNOWFLAKE_SSE') FILE_FORMAT=(TYPE=PARQUET);
CREATE STAGE INDEX_ACTIVE ENCRYPTION=(TYPE='SNOWFLAKE_SSE');
CREATE IMAGE REPOSITORY MAIL_IMAGES;
CREATE TABLE CONTROL (generation NUMBER, policy_epoch NUMBER, intake_epoch NUMBER, manifest_sha VARCHAR);
INSERT INTO CONTROL VALUES(0,0,0,NULL);
CREATE TABLE RAW_MAIL(run_id VARCHAR, path VARCHAR, file_key VARCHAR, line_no NUMBER, payload VARIANT);
CREATE TABLE FILE_LEDGER(run_id VARCHAR,path VARCHAR,file_key VARCHAR,n NUMBER, loaded TIMESTAMP_LTZ DEFAULT CURRENT_TIMESTAMP());
CREATE TABLE INDEX_OUTBOX(run_id VARCHAR,msg_key VARCHAR,rev VARCHAR,op VARCHAR,published NUMBER);
CREATE TABLE VERIFIED(run_id VARCHAR,parent NUMBER,policy_epoch NUMBER,sha VARCHAR,work_count NUMBER,expires TIMESTAMP_LTZ);
CREATE TABLE PUBLICATIONS(generation NUMBER,run_id VARCHAR,sha VARCHAR,created TIMESTAMP_LTZ DEFAULT CURRENT_TIMESTAMP());
CREATE TABLE READER_LEASE(token_hash VARCHAR,generation NUMBER,expires TIMESTAMP_LTZ);
CREATE TABLE field_head (
 batch_id VARCHAR NOT NULL, msg_key VARCHAR NOT NULL, rev VARCHAR NOT NULL,
 scope_id VARCHAR NOT NULL, sent_utc TIMESTAMP_NTZ, subject VARCHAR,
 visible_participant_rows NUMBER NOT NULL, attachment_rows NUMBER NOT NULL,
 body_parts NUMBER NOT NULL
);
CREATE TABLE field_participant (
 msg_key VARCHAR NOT NULL, rev VARCHAR NOT NULL, ordinal_no NUMBER NOT NULL,
 role_name VARCHAR NOT NULL, display_name VARCHAR, address_type VARCHAR,
 smtp_exact VARCHAR, domain_ascii VARCHAR
);
CREATE TABLE field_attachment (
 msg_key VARCHAR NOT NULL, rev VARCHAR NOT NULL, attachment_key VARCHAR NOT NULL,
 original_basename VARCHAR, extraction_state VARCHAR NOT NULL, text_parts NUMBER NOT NULL
);
CREATE TABLE field_chunk (
 msg_key VARCHAR NOT NULL, rev VARCHAR NOT NULL, source_kind VARCHAR NOT NULL,
 attachment_key VARCHAR, part_no NUMBER NOT NULL, chunk_text VARCHAR NOT NULL
);
-- Capture resolves delegated From before this feed. Retain agent provenance upstream.
-- Only FROM, TO and CC enter this general-purpose feed. Preserve role provenance.
CREATE VIEW participant_feed AS
 SELECT * FROM field_participant WHERE role_name IN ('FROM','TO','CC');
-- Scope via field_head; never grant desktop access to raw tables or stages.
-- Per-batch profiling after upstream validation. Use distinct source-term counts
-- from the real analyser to calibrate the calculator's field multiplier.
CREATE VIEW field_profile AS
WITH p AS (
 SELECT msg_key,rev,COUNT(DISTINCT smtp_exact) AS addresses,
 COUNT(DISTINCT domain_ascii) AS domains FROM participant_feed GROUP BY msg_key,rev
), a AS (
 SELECT msg_key,rev,COUNT(*) AS attachments,
 SUM(IFF(extraction_state='INDEXED',1,0)) AS indexed_files
 FROM field_attachment GROUP BY msg_key,rev
)
SELECT h.batch_id,COUNT(*) AS emails,AVG(COALESCE(p.addresses,0)) AS avg_addresses,
 AVG(COALESCE(p.domains,0)) AS avg_domains,AVG(COALESCE(a.attachments,0)) AS avg_files,
 SUM(COALESCE(a.indexed_files,0)) AS files_with_text,
 SUM(IFF(h.sent_utc IS NULL,1,0)) AS missing_sent
FROM field_head h LEFT JOIN p ON h.msg_key=p.msg_key AND h.rev=p.rev
LEFT JOIN a ON h.msg_key=a.msg_key AND h.rev=a.rev GROUP BY h.batch_id;
