-- Run as owner in chosen database. Logical table bytes, excluding Azure.
USE SCHEMA MAIL_INDEX;
SELECT table_name, row_count, bytes AS scan_bytes
FROM information_schema.tables
WHERE table_schema='MAIL_INDEX' AND table_type='BASE TABLE'
ORDER BY bytes DESC;
-- Physical billing categories. Requires account metadata access.
SELECT table_name, table_dropped, SUM(active_bytes) AS active_bytes,
       SUM(time_travel_bytes) AS time_travel_bytes,
       SUM(failsafe_bytes) AS failsafe_bytes,
       SUM(retained_for_clone_bytes) AS retained_for_clone_bytes
FROM snowflake.account_usage.table_storage_metrics
WHERE table_catalog=CURRENT_DATABASE() AND table_schema='MAIL_INDEX'
GROUP BY table_name, table_dropped ORDER BY active_bytes DESC;
-- Historical export volume; includes retries and files since removed.
SELECT batch,prefix,SUM(file_bytes) AS written_bytes,COUNT(*) AS files
FROM export_files GROUP BY batch,prefix;
