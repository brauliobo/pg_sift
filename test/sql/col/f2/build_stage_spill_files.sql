\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on

SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
-- small tables that still split into several key ranges in a parallel build
SET sift.test_limits = 'par_range_granules=1';
SET max_parallel_maintenance_workers = 4;
SET maintenance_work_mem = '1MB';
CREATE TABLE events (entity_id int, ts int, score int, payload jsonb)
	WITH (parallel_workers = 4, autovacuum_enabled = off);
INSERT INTO events
SELECT 1 + (i::bigint * 7919) % 2000, i, i % 1000,
	jsonb_build_object('kind', 'k_' || (i % 16), 'val', i % 100, 'tag', md5(i::text))
-- 80,000 rows force a spill with four workers and a 1 MiB build budget.
FROM generate_series(1, 80000) i;
VACUUM (FREEZE, ANALYZE) events;
CREATE INDEX events_col ON events USING sift_col (entity_id, ts, score, payload)
	WITH (key_order = 'entity_id, ts', paths = 'payload.kind text, payload.val int, payload.tag text');
SELECT 'parallel spill', partitions > 1, workers_launched = 4, ambuild_temp_bytes > 0,
	ambuild_temp_files <= 2 * (workers_launched + 1)
FROM sift._test_build_stats();

SET sift.enable_agg = on;
SET sift.agg_force = on;
CREATE TEMP VIEW event_totals AS
SELECT entity_id, count(*), sum(score), min(ts), max(ts) FROM events GROUP BY entity_id;
CREATE TEMP TABLE indexed AS TABLE event_totals;
SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
CREATE TEMP TABLE heap AS TABLE event_totals;
SELECT 'heap parity', NOT EXISTS (TABLE indexed EXCEPT ALL TABLE heap),
	NOT EXISTS (TABLE heap EXCEPT ALL TABLE indexed);
SELECT 'integrity', NOT EXISTS (SELECT FROM sift.check('events_col', true));
DROP TABLE indexed, heap;
DROP VIEW event_totals;
DROP TABLE events;
DROP EXTENSION pg_sift_test, pg_sift;
