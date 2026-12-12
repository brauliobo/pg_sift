\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '1MB';
SET temp_file_limit = -1;
SET jit = off;
CREATE TABLE epoch_deletes (id int, d date, amount int) WITH (autovacuum_enabled = false);
INSERT INTO epoch_deletes
SELECT id, date '2000-01-01' + d, id + d
FROM generate_series(1, 8) id CROSS JOIN generate_series(0, 63) d ORDER BY id, d;
INSERT INTO epoch_deletes SELECT id, d, -1 FROM epoch_deletes WHERE id = 1;
VACUUM (FREEZE, ANALYZE) epoch_deletes;
BEGIN;
DELETE FROM epoch_deletes WHERE amount < 0;
CREATE UNIQUE INDEX epoch_deletes_idx ON epoch_deletes USING sift_col (id, d) INCLUDE (amount)
    WITH (key_order = 'id, d', time_slice = 'day', preagg = 'off');
SELECT 'build', partitions = 1, parts_written = 64, write_payload_rows = 576, ambuild_temp_bytes = 0
FROM sift._test_build_stats(), sift._test_build_unique_stats();
COMMIT;
SELECT 'daily', sift_helpers.f2_same('SELECT d, count(*), sum(amount) FROM epoch_deletes GROUP BY d ORDER BY d');
SELECT 'clean', count(*) = 0 FROM sift.check('epoch_deletes_idx', heapallindexed => true);
DROP TABLE epoch_deletes;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
