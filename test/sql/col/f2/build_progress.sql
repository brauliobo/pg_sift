\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
CREATE TABLE readings AS SELECT i id, i % 8 grp, 'sample ' || i body FROM generate_series(1,4096) i;
VACUUM (FREEZE, ANALYZE) readings;
CREATE INDEX readings_col ON readings USING sift_col(id,grp) WITH (key_order='id',preagg='off');
SELECT DISTINCT phase_id FROM sift.resource_usage() WHERE source='last' AND scope='aggregate'
AND phase_id IN ('scan','write','publish') ORDER BY 1;
SELECT boot_val, setting, context FROM pg_settings WHERE name='sift.progress_notices';
SET sift.progress_notices = on;
SHOW sift.progress_notices;
SET sift.progress_notices = off;
SET sift.test_run_docs = 512;
CREATE INDEX readings_text ON readings USING sift(body);
SELECT DISTINCT phase_id FROM sift.resource_usage() WHERE source='last' AND scope='aggregate'
AND phase_id IN ('scan','spill_merge','write','publish') ORDER BY 1;
REINDEX INDEX readings_text;
SELECT count(*) FROM readings WHERE body @@> 'sample AND 123';
DROP TABLE readings;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
