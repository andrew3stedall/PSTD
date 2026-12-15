-- DISPOSABLE isolated installation ONLY. Uses fake manifest hashes.
-- Install 00,01,02 in a fresh database first. Never run alongside 05.
USE SCHEMA MAIL_INDEX;
USE WAREHOUSE MAIL_BUILD_WH;
EXECUTE IMMEDIATE $$
DECLARE
  unsafe_target EXCEPTION (-20003,'Expected empty sandbox');
  n INTEGER;
BEGIN
  SELECT (SELECT COUNT(*) FROM builds)+(SELECT COUNT(*) FROM mail_head)
         +(SELECT COUNT(*) FROM mail_fragment) INTO :n;
  IF (n<>0 OR CURRENT_DATABASE()<>'MAIL_INDEX_SANDBOX') THEN
    RAISE unsafe_target;
  END IF;
END;
$$;
BEGIN TRANSACTION;
INSERT INTO mail_fragment VALUES
 ('x','1','A','doc.pdf',0,2,'contract termi'),
 ('x','1','A','doc.pdf',1,2,'nation');
INSERT INTO mail_head VALUES
 ('x','1','A','scope1',2,'test','one',1,2),
 ('y','1','A','scope1',1,'test','two',0,0);
COMMIT;
CALL capture_batch();
SET b=(SELECT batch FROM v_queue);
CALL export_ready($b);
SET p=(SELECT DISTINCT prefix FROM export_files WHERE batch=$b);
SET h=SHA2('sandbox-1',256);
SET k='manifests/' || $b || '/' || $h || '.json';
CALL publish_build($b,NULL,$p,$k,$h,3,2);
CALL publish_build($b,NULL,$p,$k,$h,3,2);
BEGIN TRANSACTION;
UPDATE mail_head SET rev='2',load_id='B',source_count=0,fragment_count=0,
  scope_id='scope2' WHERE msg_key='x';
DELETE FROM mail_head WHERE msg_key='y';
COMMIT;
CALL capture_batch();
SET b2=(SELECT batch FROM v_queue);
CALL export_ready($b2);
SET p2=(SELECT DISTINCT prefix FROM export_files WHERE batch=$b2);
SET h2=SHA2('sandbox-2',256);
SET k2='manifests/' || $b2 || '/' || $h2 || '.json';
CALL publish_build($b2,$b,$p2,$k2,$h2,3,1);
-- Expect 1, 1, 0 respectively.
SELECT COUNT(*) FROM current_build WHERE batch=$b2 AND live_count=1;
SELECT COUNT(*) FROM revisions WHERE retired IS NULL AND msg_key='x'
  AND rev='2' AND scope_id='scope2';
SELECT COUNT(*) FROM v_queue;
