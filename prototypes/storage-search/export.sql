-- Read-only projection. Substitute your views. Export the single column as raw
-- NDJSON in result order, without CSV quotation or a header.
-- EMAILS has one row per globally unique message_key. sent_epoch is an integer.
-- CHUNKS holds non-overlapping fragments with zero-based sequence and true
-- source count. 'body' is reserved. Every other source is one attachment.
WITH parts AS (
    SELECT message_key, source_id, chunk_total,
           ARRAY_AGG(ARRAY_CONSTRUCT(chunk_seq, chunk_text))
               WITHIN GROUP (ORDER BY chunk_seq) AS fragments
    FROM chunks
    GROUP BY message_key, source_id, chunk_total
), sources AS (
    SELECT message_key,
           ARRAY_AGG(OBJECT_CONSTRUCT_KEEP_NULL(
               'id', source_id, 'count', chunk_total, 'chunks', fragments
           )) WITHIN GROUP (ORDER BY source_id) AS parts
    FROM parts
    GROUP BY message_key
)
SELECT TO_JSON(OBJECT_CONSTRUCT_KEEP_NULL(
    'key', e.message_key, 'sent', e.sent_epoch, 'sender', e.sender,
    'subject', e.subject, 'sources', COALESCE(s.parts, ARRAY_CONSTRUCT())
)) AS ndjson
FROM emails e LEFT JOIN sources s ON e.message_key = s.message_key
ORDER BY e.sent_epoch DESC, e.message_key ASC;
