-- VACUUM skips index orphan sweeps on clean zero-dead-row/zero-abort appends and combines dead-TID deletion with orphan sweeps into a single index pass.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION ios_zero_fetches(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
	node_type text;
	fetches int;
BEGIN
	IF position('pg_sift' in current_setting('shared_preload_libraries')) = 0 THEN
		RETURN true;
	END IF;
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO plan;
	node_type := jsonb_path_query_first(plan, '$.**."Node Type"') #>> '{}';
	fetches := (jsonb_path_query_first(plan, '$.**."Heap Fetches"'))::text::int;
	RETURN node_type = 'Index Only Scan' AND fetches = 0;
END $$;

-- Part 1: plain VACUUM sequence
CREATE TABLE events (id int, k int, v int, payload text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO events SELECT g, g, g, md5(g::text) FROM generate_series(1, 20000) g;
CREATE INDEX events_k ON events (k);
VACUUM events;
ANALYZE events;

-- Append 50 rows + VACUUM: zero dead rows, zero aborts -> no index bulk delete (at most the btvacuumcleanup metapage probe)
INSERT INTO events SELECT g, g, g, md5(g::text) FROM generate_series(20001, 20050) g;
SELECT pg_stat_force_next_flush();
SELECT coalesce(idx_blks_read + idx_blks_hit, 0) AS b0,
       coalesce(idx_blks_read, 0) AS r0
FROM pg_statio_user_indexes WHERE indexrelname = 'events_k' \gset
VACUUM events;
SELECT pg_stat_force_next_flush();
SELECT coalesce(idx_blks_read, 0) - :r0 = 0 AS clean_append_zero_idx_reads,
       coalesce(idx_blks_read + idx_blks_hit, 0) - :b0 <= 1 AS clean_append_no_index_scan
FROM pg_statio_user_indexes WHERE indexrelname = 'events_k';

-- Delete 100 rows + VACUUM: single index pass (<= 1.25x index pages)
DELETE FROM events WHERE id BETWEEN 1001 AND 1100;
SELECT pg_stat_force_next_flush();
SELECT coalesce(idx_blks_read + idx_blks_hit, 0) AS b1,
       greatest(pg_relation_size('events_k') / current_setting('block_size')::bigint, 1) AS ipages
FROM pg_statio_user_indexes WHERE indexrelname = 'events_k' \gset
VACUUM events;
SELECT pg_stat_force_next_flush();
SELECT coalesce(idx_blks_read + idx_blks_hit, 0) - :b1 <= ceil(1.25 * :ipages) AS single_index_pass
FROM pg_statio_user_indexes WHERE indexrelname = 'events_k';

SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT count(*) AS live_rows FROM events WHERE k >= 0;
SELECT ios_zero_fetches('SELECT k FROM events WHERE k BETWEEN 500 AND 600') AS index_only_zero_heap_fetches;

DROP TABLE events;
RESET enable_seqscan;
RESET enable_bitmapscan;

-- Part 2: independent VACUUM FREEZE sequence on reset data
CREATE TABLE events (id int, k int, v int, payload text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO events SELECT g, g, g, md5(g::text) FROM generate_series(1, 20000) g;
CREATE INDEX events_k ON events (k);
VACUUM events;
ANALYZE events;

-- 2a. Clean append 50 rows + VACUUM FREEZE: <= 1 probe and 0 heap fetches
INSERT INTO events SELECT g, g, g, md5(g::text) FROM generate_series(20001, 20050) g;
SELECT pg_stat_force_next_flush();
SELECT coalesce(idx_blks_read + idx_blks_hit, 0) AS fb0
FROM pg_statio_user_indexes WHERE indexrelname = 'events_k' \gset
VACUUM FREEZE events;
SELECT pg_stat_force_next_flush();
SELECT coalesce(idx_blks_read + idx_blks_hit, 0) - :fb0 <= 1 AS freeze_clean_append_no_index_scan
FROM pg_statio_user_indexes WHERE indexrelname = 'events_k';
SELECT ios_zero_fetches('SELECT k FROM events WHERE k BETWEEN 20001 AND 20050') AS freeze_append_zero_heap_fetches;

-- 2b. Delete 100 rows + VACUUM FREEZE: <= ceil(1.25 * pages) and 0 heap fetches
DELETE FROM events WHERE id BETWEEN 1001 AND 1100;
SELECT pg_stat_force_next_flush();
SELECT coalesce(idx_blks_read + idx_blks_hit, 0) AS fb1,
       greatest(pg_relation_size('events_k') / current_setting('block_size')::bigint, 1) AS fipages1
FROM pg_statio_user_indexes WHERE indexrelname = 'events_k' \gset
VACUUM FREEZE events;
SELECT pg_stat_force_next_flush();
SELECT coalesce(idx_blks_read + idx_blks_hit, 0) - :fb1 <= ceil(1.25 * :fipages1) AS freeze_delete_single_index_pass
FROM pg_statio_user_indexes WHERE indexrelname = 'events_k';
SELECT ios_zero_fetches('SELECT k FROM events WHERE k BETWEEN 900 AND 1200') AS freeze_delete_zero_heap_fetches;

-- 2c. Rolled-back savepoint + delete 100 rows + VACUUM FREEZE: combined single pass, 0 heap fetches, exact totals
BEGIN;
INSERT INTO events SELECT g, g, g, 'a' FROM generate_series(20051, 20070) g;
SAVEPOINT s;
INSERT INTO events SELECT g, g, g, 'b' FROM generate_series(30001, 30100) g;
ROLLBACK TO SAVEPOINT s;
COMMIT;
DELETE FROM events WHERE id BETWEEN 2001 AND 2100;
SELECT pg_stat_force_next_flush();
SELECT coalesce(idx_blks_read + idx_blks_hit, 0) AS fb2,
       greatest(pg_relation_size('events_k') / current_setting('block_size')::bigint, 1) AS fipages2
FROM pg_statio_user_indexes WHERE indexrelname = 'events_k' \gset
VACUUM FREEZE events;
SELECT pg_stat_force_next_flush();
SELECT coalesce(idx_blks_read + idx_blks_hit, 0) - :fb2 <= ceil(1.25 * :fipages2) AS freeze_combined_single_index_pass
FROM pg_statio_user_indexes WHERE indexrelname = 'events_k';
SELECT ios_zero_fetches('SELECT k FROM events WHERE k BETWEEN 20001 AND 30100') AS freeze_combined_zero_heap_fetches;

SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT count(*) AS freeze_live_rows, sum(k) AS freeze_live_sum FROM events WHERE k >= 0;

DROP TABLE events;
DROP FUNCTION ios_zero_fetches(text);
RESET enable_seqscan;
RESET enable_bitmapscan;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET client_min_messages;
