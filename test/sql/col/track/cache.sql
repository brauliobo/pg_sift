\pset format unaligned
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE t (a int, b int) WITH (autovacuum_enabled = false);
INSERT INTO t SELECT i, i FROM generate_series(1, 12000) i;
CREATE INDEX t_a ON t USING sift_col (a, b) WITH (track_changes = 'ctid') WHERE b % 2 = 0;
CREATE INDEX t_b ON t USING sift_col ((b + 1), a) WITH (track_changes = 'ctid');

BEGIN;
SELECT coalesce(sum(total_bytes), 0) AS before FROM pg_backend_memory_contexts WHERE name = 'ExecutorState' \gset
UPDATE t SET a = a + 12000 WHERE a <= 6000;
SELECT sum(total_bytes) - :before < 1024 * 1024 AS update_memory_bounded FROM pg_backend_memory_contexts WHERE name = 'ExecutorState';
DELETE FROM t WHERE a <= 12000;
SELECT sum(total_bytes) - :before < 1024 * 1024 AS delete_memory_bounded FROM pg_backend_memory_contexts WHERE name = 'ExecutorState';

SAVEPOINT s;
DROP INDEX t_b;
UPDATE t SET a = -a WHERE b <= 2;
ROLLBACK TO s;
ALTER TABLE t ADD COLUMN c int;
UPDATE t SET a = a + 6000, c = b WHERE b <= 2;
COMMIT;
SELECT count(*) = 0 AS cache_released FROM pg_backend_memory_contexts WHERE name = 'sift_col track cache';

SET enable_seqscan = off;
SELECT array_agg(a ORDER BY b) = ARRAY(SELECT i + 12000 + CASE WHEN i = 2 THEN 6000 ELSE 0 END
	FROM generate_series(2, 6000, 2) i) AS partial_matches
FROM t WHERE b % 2 = 0 AND a > 0;
SELECT array_agg(a ORDER BY b + 1) = ARRAY(SELECT i + 12000 + CASE WHEN i <= 2 THEN 6000 ELSE 0 END
	FROM generate_series(1, 6000) i) AS expression_matches
FROM t WHERE b + 1 > 0;
SELECT count(*) AS problems FROM sift.check('t_a', true);
SELECT count(*) AS problems FROM sift.check('t_b', true);

BEGIN;
DELETE FROM t WHERE b = 2;
TRUNCATE t;
INSERT INTO t VALUES (1, 2), (2, 4);
DELETE FROM t WHERE b = 2;
COMMIT;
BEGIN;
DELETE FROM t WHERE b = 4;
ROLLBACK;
SELECT count(*) = 0 AS cache_released FROM pg_backend_memory_contexts WHERE name = 'sift_col track cache';
DISCARD ALL;
DROP INDEX t_a;
DELETE FROM t WHERE b = 4;
SELECT count(*) AS problems FROM sift.check('t_b', true);
DROP TABLE t;
DROP EXTENSION pg_sift;
