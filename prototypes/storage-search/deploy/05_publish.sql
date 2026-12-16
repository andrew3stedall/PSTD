-- Trusted publisher sets $run and $digest after independent verification.
USE SCHEMA MAIL_SEARCH.IDX;
EXECUTE IMMEDIATE $$
DECLARE
 bad EXCEPTION (-20002,'Unverified, expired, duplicate or stale publication');
 n NUMBER;
 g NUMBER;
BEGIN
 BEGIN TRANSACTION;
 UPDATE CONTROL SET generation=generation+1,manifest_sha=$digest
 WHERE REGEXP_LIKE($digest,'[a-f0-9]{64}')
 AND NOT EXISTS(SELECT 1 FROM PUBLICATIONS WHERE run_id=$run)
 AND EXISTS(SELECT 1 FROM VERIFIED v WHERE v.run_id=$run AND v.sha=$digest
 AND v.parent=CONTROL.generation AND v.policy_epoch=CONTROL.policy_epoch AND v.expires>CURRENT_TIMESTAMP());
 IF (SQLROWCOUNT<>1) THEN RAISE bad; END IF;
 SELECT generation INTO :g FROM CONTROL;
 SELECT work_count INTO :n FROM VERIFIED WHERE run_id=$run AND sha=$digest AND parent=:g-1;
 UPDATE INDEX_OUTBOX SET published=:g WHERE run_id=$run AND published IS NULL;
 IF (SQLROWCOUNT<>n OR n IS NULL OR n<1) THEN RAISE bad; END IF;
 INSERT INTO PUBLICATIONS(generation,run_id,sha) VALUES(:g,$run,$digest);
 COMMIT;
EXCEPTION WHEN OTHER THEN ROLLBACK; RAISE;
END;
$$;
