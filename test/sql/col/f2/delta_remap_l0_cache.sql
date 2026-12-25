-- Backend-cached per-partition col_delta TID remap maps:
-- 1) Autocommit single-row UPDATEs on recently-inserted L0 rows build the remap map once and reuse it
--    across subsequent autocommit transactions (L0-only PartTail updates do not invalidate cd_appends).
-- 2) Multi-hop chained UPDATEs on published rows across autocommit transactions and concurrent backends
--    still remap cleanly and preserve 100% parity with a heap twin.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION dblink;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\pset format unaligned
\pset tuples_only on

CREATE TABLE t (id bigint PRIMARY KEY, c1 int, c2 int, deleted_at timestamptz, pad text) WITH (fillfactor = 100);
CREATE TABLE t_heap (LIKE t);

INSERT INTO t SELECT g, g % 100, g % 50, NULL, repeat('x', 32) FROM generate_series(1, 5000) g;
INSERT INTO t_heap SELECT * FROM t;

CREATE INDEX t_idx ON t USING sift_col (id, c1, c2, deleted_at, pad) WITH (track_changes = 'id');

-- Build a col_delta chain on published rows
UPDATE t SET c1 = c1 + 1 WHERE id <= 300;
UPDATE t_heap SET c1 = c1 + 1 WHERE id <= 300;

-- Insert fresh L0 rows
INSERT INTO t SELECT g, g % 100, g % 50, NULL, repeat('y', 32) FROM generate_series(5001, 5050) g;
INSERT INTO t_heap SELECT g, g % 100, g % 50, NULL, repeat('y', 32) FROM generate_series(5001, 5050) g;

-- First batch of 20 autocommit single-row L0 updates: builds remap map once, reuses for the remaining 19
SELECT sift._test_col_delta_remap_builds() IS NOT NULL;
SELECT format('UPDATE t SET deleted_at = ''2026-01-01 00:00:00+00''::timestamptz WHERE id = %s;', 5001 + g)
FROM generate_series(0, 19) g
\gexec
UPDATE t_heap SET deleted_at = '2026-01-01 00:00:00+00'::timestamptz WHERE id BETWEEN 5001 AND 5020;
SELECT 'first L0 batch builds remap once across 20 autocommit txs' AS check, c[1] = 20 AND c[2] = 1 AS ok
FROM sift._test_col_delta_remap_builds() c;

-- Second batch of 20 autocommit single-row L0 updates: 0 rebuilds (warm backend cache survives L0 commits)
SELECT pg_stat_force_next_flush();
SELECT pg_stat_reset();
SELECT format('UPDATE t SET deleted_at = ''2026-01-02 00:00:00+00''::timestamptz WHERE id = %s;', 5021 + g)
FROM generate_series(0, 19) g
\gexec
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT 'second L0 batch within 8 index buffers per row' AS check,
       coalesce(idx_blks_hit, 0) + coalesce(idx_blks_read, 0) <= 160 AS ok
FROM pg_statio_user_indexes
WHERE indexrelname = 't_idx';
UPDATE t_heap SET deleted_at = '2026-01-02 00:00:00+00'::timestamptz WHERE id BETWEEN 5021 AND 5040;
SELECT 'second L0 batch reuses cached remap with 0 rebuilds' AS check, c[1] = 20 AND c[2] = 0 AS ok
FROM sift._test_col_delta_remap_builds() c;

-- Multi-hop chained UPDATEs on the same published rows across separate autocommit transactions
UPDATE t SET c1 = c1 + 10 WHERE id IN (1, 2, 3, 150, 300);
UPDATE t SET c2 = c2 + 20 WHERE id IN (1, 2, 3, 150, 300);
UPDATE t SET c1 = c1 + 30, deleted_at = '2026-02-01 00:00:00+00'::timestamptz WHERE id IN (1, 2, 3, 150, 300);
UPDATE t SET c2 = c2 + 40 WHERE id IN (1, 2, 3, 150, 300);
UPDATE t_heap SET c1 = c1 + 40, c2 = c2 + 60, deleted_at = '2026-02-01 00:00:00+00'::timestamptz WHERE id IN (1, 2, 3, 150, 300);

-- Concurrent backend updates a published row (moving its TID and bumping cd_appends),
-- then main backend updates the same row in a new autocommit tx (cache must invalidate and remap)
SELECT dblink_connect('other', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('other', 'UPDATE t SET c1 = c1 + 100 WHERE id = 200');
SELECT dblink_exec('other', 'UPDATE t SET c2 = c2 + 200 WHERE id = 200');
SELECT dblink_disconnect('other');

UPDATE t SET c1 = c1 + 5, c2 = c2 + 6 WHERE id = 200;
UPDATE t_heap SET c1 = c1 + 105, c2 = c2 + 206 WHERE id = 200;

-- Subsequent L0 updates after col_delta changed rebuild once, then stay at 0
SELECT sift._test_col_delta_remap_builds() IS NOT NULL;
SELECT format('UPDATE t SET deleted_at = ''2026-01-03 00:00:00+00''::timestamptz WHERE id = %s;', 5041 + g)
FROM generate_series(0, 9) g
\gexec
UPDATE t_heap SET deleted_at = '2026-01-03 00:00:00+00'::timestamptz WHERE id BETWEEN 5041 AND 5050;
SELECT 'post-delta L0 batch rebuilds at most once' AS check, c[1] = 10 AND c[2] <= 1 AS ok
FROM sift._test_col_delta_remap_builds() c;

-- Structural integrity and 100% bidirectional parity
SELECT sift.verify('public.t_idx', true);
SELECT 'sift.check clean' AS check, count(*) = 0 AS ok FROM sift.check('public.t_idx', true);

SET enable_seqscan = off;
WITH idx AS MATERIALIZED (SELECT id, c1, c2, deleted_at, pad FROM t WHERE c1 >= 0),
     ref AS MATERIALIZED (SELECT id, c1, c2, deleted_at, pad FROM t_heap WHERE c1 >= 0)
SELECT 'bidirectional parity' AS check, count(*) = 0 AS ok
FROM ((TABLE idx EXCEPT ALL TABLE ref) UNION ALL (TABLE ref EXCEPT ALL TABLE idx)) d;
RESET enable_seqscan;

DROP TABLE t, t_heap;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
