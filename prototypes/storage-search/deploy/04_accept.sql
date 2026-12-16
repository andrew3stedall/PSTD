-- Only after comparing frozen rows with the producer inventory.
EXECUTE IMMEDIATE $$
DECLARE
 bad EXCEPTION (-20001,'Empty, malformed, duplicate or stale batch');
BEGIN
 BEGIN TRANSACTION;
 UPDATE CONTROL SET intake_epoch=intake_epoch+1 WHERE intake_epoch=$fence;
 IF (SQLROWCOUNT<>1) THEN RAISE bad; END IF;
 IF (NOT EXISTS(SELECT 1 FROM pending_mail) OR
 EXISTS(SELECT 1 FROM pending_mail WHERE run_id<>$batch OR file_key IS NULL OR path IS NULL
 OR payload IS NULL OR NOT IS_OBJECT(payload)) OR
 EXISTS(SELECT path FROM pending_mail GROUP BY path HAVING COUNT(DISTINCT file_key)<>1
 OR COUNT(DISTINCT line_no)<>COUNT(*)) OR
 EXISTS(SELECT 1 FROM pending_mail JOIN FILE_LEDGER USING(path))) THEN RAISE bad; END IF;
 INSERT INTO RAW_MAIL SELECT * FROM pending_mail;
 INSERT INTO FILE_LEDGER(run_id,path,file_key,n)
 SELECT run_id,path,file_key,COUNT(*) FROM pending_mail GROUP BY run_id,path,file_key;
 COMMIT;
EXCEPTION WHEN OTHER THEN ROLLBACK; RAISE;
END;
$$;
