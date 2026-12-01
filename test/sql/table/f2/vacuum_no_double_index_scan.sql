-- VACUUM skips index orphan sweeps on clean zero-dead-row/zero-abort appends and combines dead-TID deletion with orphan sweeps into a single index pass.
CREATE EXTENSION IF NOT EXISTS pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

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

CREATE FUNCTION ios_zero_fetches(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
	IF position('pg_sift' in current_setting('shared_preload_libraries')) = 0 THEN
		RETURN true;
	END IF;
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO plan;
	RETURN coalesce((jsonb_path_query_first(plan, '$.**."Heap Fetches"'))::text::int, -1) = 0;
END $$;
SELECT ios_zero_fetches('SELECT k FROM events WHERE k BETWEEN 500 AND 600') AS index_only_zero_heap_fetches;

DROP TABLE events;
DROP FUNCTION ios_zero_fetches(text);
DROP EXTENSION pg_sift;
