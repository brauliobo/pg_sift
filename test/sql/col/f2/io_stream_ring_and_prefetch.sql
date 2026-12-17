-- Verify core/f2/io_stream.c ring threshold and selective strategy + prefetch parity:
--   1. Scans over an index smaller than shared_buffers / 4 must never use BAS_BULKREAD
--      (pg_stat_io bulkread delta = 0), even when the index exceeds 16 blocks.
--   2. Selective scans (SIFT_IOS_SELECTIVE) must not use BAS_BULKREAD and must keep
--      advise-only prefetch active (Async Read Batches > 0) with exact answer parity.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';

CREATE TABLE io_ring_items (
	id int PRIMARY KEY,
	grp int NOT NULL,
	val float8 NOT NULL,
	tag text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO io_ring_items
SELECT
	i,
	i % 100,
	(i % 1000) / 10.0,
	'k_' || i || '_' || md5(i::text)
FROM generate_series(1, 32000) i;

CREATE INDEX io_ring_items_col ON io_ring_items USING sift_col (id, grp, val, tag)
	WITH (key_order = 'grp');
SELECT sift.col_merge('io_ring_items_col', true) >= 0 AS merged;
VACUUM (FREEZE, ANALYZE) io_ring_items;

CREATE FUNCTION pg_temp.check_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	d bigint;
BEGIN
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	SET LOCAL sift.enable_col_scan = off;
	EXECUTE 'CREATE TEMP TABLE ref_out ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_scan = on;
	SET LOCAL sift.enable_col_scan = on;
	EXECUTE 'CREATE TEMP TABLE sift_out ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO d FROM (
		(TABLE ref_out EXCEPT ALL TABLE sift_out)
		UNION ALL
		(TABLE sift_out EXCEPT ALL TABLE ref_out)
	) x;
	DROP TABLE ref_out, sift_out;
	RETURN d = 0;
END $$;

-- 1. Exact parity against stock PostgreSQL for full and selective aggregates.
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT
	pg_temp.check_parity(
		'SELECT grp, count(*)::bigint AS n, round(avg(val)::numeric, 6) AS avg_v, count(DISTINCT tag)::bigint AS d_tags FROM io_ring_items GROUP BY grp'
	) AS full_parity,
	pg_temp.check_parity(
		'SELECT grp, count(*)::bigint AS n, round(avg(val)::numeric, 6) AS avg_v, count(DISTINCT tag)::bigint AS d_tags FROM io_ring_items WHERE grp BETWEEN 10 AND 49 GROUP BY grp'
	) AS selective_parity;
COMMIT;

-- 2. Measure pg_stat_io bulkread delta (pg_buffercache-free) with backend cache disabled.
SET sift.backend_cache_kb = 0;

SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT COALESCE(SUM(reads + hits), 0) AS bulk0
FROM pg_stat_io
WHERE backend_type = 'client backend' AND object = 'relation' AND context = 'bulkread' \gset

DO $$
DECLARE
	j jsonb;
	n jsonb;
BEGIN
	EXECUTE $q$
		EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON)
		SELECT grp, count(*)::bigint AS n, round(avg(val)::numeric, 6) AS avg_v, count(DISTINCT tag)::bigint AS d_tags
		FROM io_ring_items
		GROUP BY grp
	$q$ INTO j;
	SELECT x INTO n FROM jsonb_path_query(j, 'lax $.** ? (exists(@."Sift"))') x LIMIT 1;
	PERFORM set_config('t.full_batches', COALESCE((n->'Sift'->'I/O and Memory'->>'Async Read Batches')::bigint, 0)::text, false);
	PERFORM set_config('t.full_blocks', COALESCE((n->'Sift'->'I/O and Memory'->>'Async Read Blocks')::bigint, 0)::text, false);
END $$;

SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT COALESCE(SUM(reads + hits), 0) AS bulk1
FROM pg_stat_io
WHERE backend_type = 'client backend' AND object = 'relation' AND context = 'bulkread' \gset

DO $$
DECLARE
	j jsonb;
	n jsonb;
BEGIN
	EXECUTE $q$
		EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON)
		SELECT grp, count(*)::bigint AS n, round(avg(val)::numeric, 6) AS avg_v, count(DISTINCT tag)::bigint AS d_tags
		FROM io_ring_items
		WHERE grp BETWEEN 10 AND 49
		GROUP BY grp
	$q$ INTO j;
	SELECT x INTO n FROM jsonb_path_query(j, 'lax $.** ? (exists(@."Sift"))') x LIMIT 1;
	PERFORM set_config('t.sel_batches', COALESCE((n->'Sift'->'I/O and Memory'->>'Async Read Batches')::bigint, 0)::text, false);
END $$;

SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT COALESCE(SUM(reads + hits), 0) AS bulk2
FROM pg_stat_io
WHERE backend_type = 'client backend' AND object = 'relation' AND context = 'bulkread' \gset

WITH sizes AS (
	SELECT
		(pg_relation_size('io_ring_items_col'::regclass) / 8192)::bigint AS idx_blks,
		(SELECT setting::bigint FROM pg_settings WHERE name = 'shared_buffers') AS sb_blks
)
SELECT
	idx_blks >= 16 AS idx_over_16_blocks,
	idx_blks < sb_blks / 4 AS idx_under_quarter_sb,
	(:bulk1 - :bulk0) = 0 AS full_zero_bulkread,
	(:bulk2 - :bulk1) = 0 AS selective_zero_bulkread,
	current_setting('t.full_batches')::bigint > 0 AS full_prefetch_active,
	current_setting('t.full_blocks')::bigint > 0 AS full_prefetch_blocks_gt0,
	current_setting('t.sel_batches')::bigint > 0 AS selective_prefetch_active
FROM sizes;

DROP TABLE io_ring_items;
RESET sift.backend_cache_kb;
RESET maintenance_work_mem;
RESET work_mem;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET client_min_messages;
