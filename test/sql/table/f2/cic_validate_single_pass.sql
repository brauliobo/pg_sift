-- CREATE INDEX CONCURRENTLY validation scans a sift_table in a single pass via tuplesort_begin_datum, even at minimum maintenance_work_mem and sparse virtual blocks.
CREATE EXTENSION IF NOT EXISTS pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE events (id int NOT NULL, k int, payload text) USING sift_table WITH (autovacuum_enabled = false);
\o /dev/null
SELECT stmt
FROM generate_series(500, 1, -1) g,
LATERAL (VALUES
	(1, format('INSERT INTO events SELECT g, g %% 17, md5(g::text) || md5((g * 7)::text) || md5((g * 13)::text) FROM generate_series(%s, %s, -1) g', g * 16, (g - 1) * 16 + 1)),
	(2, 'DISCARD ALL')
) s(ord, stmt)
ORDER BY g DESC, ord
\gexec
\o

SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.backend_cache_kb = 0;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
VACUUM events;

SELECT pg_stat_force_next_flush();
SELECT coalesce(sum(heap_blks_read + heap_blks_hit), 0) AS b0 FROM pg_statio_user_tables WHERE relname = 'events' \gset
SELECT count(*) AS total_rows, sum(id) AS total_id, sum(length(payload)) AS total_len FROM events;
SELECT pg_stat_force_next_flush();
SELECT sum(heap_blks_read + heap_blks_hit) - :b0 AS single_pass FROM pg_statio_user_tables WHERE relname = 'events' \gset

SET maintenance_work_mem = '64kB';
SELECT sum(heap_blks_read + heap_blks_hit) AS b1 FROM pg_statio_user_tables WHERE relname = 'events' \gset
CREATE INDEX CONCURRENTLY events_id_idx ON events (id);
RESET maintenance_work_mem;
RESET sift.backend_cache_kb;

SELECT pg_stat_force_next_flush();
SELECT sum(heap_blks_read + heap_blks_hit) - :b1 AS cic_blks FROM pg_statio_user_tables WHERE relname = 'events' \gset
SELECT :cic_blks <= 3 * :single_pass AS cic_single_pass_bounded;
SELECT indisvalid FROM pg_index WHERE indexrelid = 'events_id_idx'::regclass;

SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT count(*) AS idx_rows, sum(id) AS idx_sum FROM events WHERE id >= 0;
RESET enable_seqscan;
RESET enable_bitmapscan;

DROP TABLE events;
DROP EXTENSION pg_sift;
