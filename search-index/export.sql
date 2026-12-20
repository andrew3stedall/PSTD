-- Template for the input in CONTRACT.md. Run against Snowflake 10.44 by tests/snowflake_roundtrip.py.
-- Needs the revision mapping of HANDOFF.md step 4: FIELD_HEAD with SOURCE_SEQ NUMBER and
-- PAYLOAD_HASH, and one INDEX_OUTBOX row per changed message. Set $run before use.
-- Choose docs_per_shard so that each shard file stays below the 5 GB single file limit.
USE SCHEMA MAIL_SEARCH.IDX;
SET docs_per_shard = 50000;

CREATE TEMPORARY TABLE WORK AS
WITH w AS (
 SELECT o.msg_key, o.rev, o.op, h.source_seq, h.payload_hash, h.scope_id,
        DATE_PART(EPOCH_MICROSECOND, h.sent_utc) AS sent_us, h.subject,
        IFF(o.op='DELETE', 0, h.visible_participant_rows) AS visible_participant_rows,
        IFF(o.op='DELETE', 0, h.attachment_rows) AS attachment_rows,
        IFF(o.op='DELETE', 0, h.body_parts) AS body_parts,
        ROW_NUMBER() OVER (ORDER BY h.sent_utc DESC NULLS LAST, o.msg_key) - 1 AS n
 FROM INDEX_OUTBOX o JOIN FIELD_HEAD h ON h.msg_key=o.msg_key AND h.rev=o.rev
 WHERE o.run_id=$run
)
SELECT FLOOR(n / $docs_per_shard)::NUMBER(9,0) AS shard,
       MOD(n, $docs_per_shard)::NUMBER(9,0) AS doc_no, * EXCLUDE n FROM w;

-- Repeat the four statements for each shard. SINGLE=TRUE keeps the row order.
-- Snowflake 10.44 writes NUMBER(p,0) as FIXED_LEN_BYTE_ARRAY decimals, which the builder rejects.
-- BIGINT gives INT64 but wraps silently outside 64 bits, and INT gives INT32 and wraps outside
-- 32 bits. The NUMBER(p,0) cast first fails on an out-of-range value, then BIGINT sets INT64.
SET shard = 0;

COPY INTO @INDEX_BUILD/run/s0/head.parquet FROM (
 SELECT doc_no::BIGINT AS "doc_no", msg_key AS "msg_key", rev AS "rev",
        source_seq::NUMBER(18,0)::BIGINT AS "source_seq", op AS "op", payload_hash AS "payload_hash",
        scope_id AS "scope_id", sent_us::NUMBER(18,0)::BIGINT AS "sent_us", subject AS "subject",
        visible_participant_rows::NUMBER(9,0)::BIGINT AS "visible_participant_rows",
        attachment_rows::NUMBER(9,0)::BIGINT AS "attachment_rows", body_parts::NUMBER(9,0)::BIGINT AS "body_parts"
 FROM WORK WHERE shard=$shard ORDER BY doc_no
) FILE_FORMAT=(TYPE=PARQUET) HEADER=TRUE SINGLE=TRUE MAX_FILE_SIZE=5368709120 DETAILED_OUTPUT=TRUE;

COPY INTO @INDEX_BUILD/run/s0/participant.parquet FROM (
 SELECT w.doc_no::BIGINT AS "doc_no", p.msg_key AS "msg_key", p.rev AS "rev",
        p.ordinal_no::NUMBER(9,0)::BIGINT AS "ordinal_no", p.role_name AS "role_name",
        p.display_name AS "display_name", p.address_type AS "address_type",
        p.smtp_exact AS "smtp_exact", p.domain_ascii AS "domain_ascii"
 FROM WORK w JOIN PARTICIPANT_FEED p ON p.msg_key=w.msg_key AND p.rev=w.rev
 WHERE w.shard=$shard AND w.op='UPSERT' ORDER BY w.doc_no, p.ordinal_no
) FILE_FORMAT=(TYPE=PARQUET) HEADER=TRUE SINGLE=TRUE MAX_FILE_SIZE=5368709120 DETAILED_OUTPUT=TRUE;

COPY INTO @INDEX_BUILD/run/s0/attachment.parquet FROM (
 SELECT w.doc_no::BIGINT AS "doc_no", a.msg_key AS "msg_key", a.rev AS "rev",
        a.attachment_key AS "attachment_key", a.original_basename AS "original_basename",
        a.extraction_state AS "extraction_state", a.text_parts::NUMBER(9,0)::BIGINT AS "text_parts"
 FROM WORK w JOIN FIELD_ATTACHMENT a ON a.msg_key=w.msg_key AND a.rev=w.rev
 WHERE w.shard=$shard AND w.op='UPSERT' ORDER BY w.doc_no, a.attachment_key
) FILE_FORMAT=(TYPE=PARQUET) HEADER=TRUE SINGLE=TRUE MAX_FILE_SIZE=5368709120 DETAILED_OUTPUT=TRUE;

COPY INTO @INDEX_BUILD/run/s0/chunk.parquet FROM (
 SELECT w.doc_no::BIGINT AS "doc_no", c.msg_key AS "msg_key", c.rev AS "rev",
        c.source_kind AS "source_kind", c.attachment_key AS "attachment_key",
        c.part_no::NUMBER(9,0)::BIGINT AS "part_no", c.chunk_text AS "chunk_text"
 FROM WORK w JOIN FIELD_CHUNK c ON c.msg_key=w.msg_key AND c.rev=w.rev
 WHERE w.shard=$shard AND w.op='UPSERT' ORDER BY w.doc_no, c.attachment_key NULLS FIRST, c.part_no
) FILE_FORMAT=(TYPE=PARQUET) HEADER=TRUE SINGLE=TRUE MAX_FILE_SIZE=5368709120 DETAILED_OUTPUT=TRUE;

-- An operator step writes export.json last, with rows from independent counts and bytes and
-- SHA-256 from the downloaded files. The builder rejects any difference.
