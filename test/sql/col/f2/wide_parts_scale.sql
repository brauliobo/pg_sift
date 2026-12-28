-- Format 2.1 WAL-logged Wide Column-Stream Parts scale-law test:
-- 200-column wide sift_table querying 3 cols vs 20 cols verifies:
--   1. Parts are stored as Format 2.1 WAL-logged wide parts (hdr_version = 2, fmt21_flags & 1 = 1)
--      and the relation metapage advertises SIFT_F21_WIDE_PARTS (compat_flags & (1 << 8) != 0).
--   2. Querying 3 columns opens & reads strictly O(3) contiguous column streams, touching far fewer
--      compressed bytes, 64 KB blocks, and PG shared buffers than 20 columns (and NOT O(200)).
--   3. Exact answers and sift.check() = 0.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
\set VERBOSITY terse
SET sift.format_version = '2.1';
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION wide_io_stats(reset bool)
RETURNS TABLE(blocks_read int8, disk_bytes_read int8, raw_bytes_served int8, streams_opened int8,
              cache_hits int8, cache_misses int8)
AS 'pg_sift', 'sift_test_wide_io_stats' LANGUAGE C STRICT;

CREATE FUNCTION wide_part_bytes(rel regclass) RETURNS int8
AS 'pg_sift', 'sift_test_wide_part_bytes' LANGUAGE C STRICT;

CREATE FUNCTION meta_compat_flags(rel regclass) RETURNS int8
AS 'pg_sift', 'sift_test_meta_compat_flags' LANGUAGE C STRICT;

-- Build a 200-column wide table (id + c1..c199) using sift_table
DO $$
DECLARE
	cols text := 'id int PRIMARY KEY';
	vals text := 'i';
	k int;
BEGIN
	FOR k IN 1..199 LOOP
		cols := cols || format(', c%s int NOT NULL', k);
		vals := vals || format(', ((i * %s) %% 10000) + %s', (k % 19) + 1, k);
	END LOOP;
	EXECUTE format('CREATE TABLE facts_wide (%s) USING sift_table', cols);
	EXECUTE format('INSERT INTO facts_wide SELECT %s FROM generate_series(1, 4000) i', vals);
END $$;

-- Collect statistics before promotion so ANALYZE leaves the wide stream directories cold.
ANALYZE facts_wide;
SELECT sift.promote('facts_wide') >= 0 AS promoted;
-- Warm planner / relcache metadata and shared wide header/id streams (via unused c4) once before measuring 3-col vs 20-col projection I/O
SELECT count(*), sum(c4::int8) FROM facts_wide WHERE id > 0;

SELECT major, minor, (meta_compat_flags('facts_wide') & 256) = 256 AS has_f21_wide_compat
FROM sift.index_format('facts_wide');
SELECT count(*) > 0 AS has_wide_parts,
       bool_and(hdr_version = 2 AND (fmt21_flags & 1) = 1 AND desc_f21) AS all_wide_21
FROM sift._test_f2_part_versions('facts_wide');
SELECT wide_part_bytes('facts_wide') > 0 AS has_wide_extents;

-- Measure wide column-stream I/O and PG buffer touches for 3-col vs 20-col projection
CREATE FUNCTION measure_wide_query(q text)
RETURNS TABLE(sum_val int8, streams_opened int8, disk_bytes int8, blocks_read int8, pg_shared_blocks int8)
LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	io record;
BEGIN
	PERFORM * FROM wide_io_stats(true);
	EXECUTE q INTO sum_val;
	SELECT * INTO io FROM wide_io_stats(false);
	streams_opened := io.streams_opened;
	disk_bytes := io.disk_bytes_read;
	blocks_read := io.blocks_read;

	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO j;
	pg_shared_blocks := coalesce(
		((j->0->'Plan'->>'Shared Hit Blocks')::int8 + (j->0->'Plan'->>'Shared Read Blocks')::int8),
		0);
	RETURN NEXT;
END $$;

WITH
q3 AS MATERIALIZED (
	SELECT * FROM measure_wide_query(
		'SELECT sum(c1::int8 + c2 + c3) FROM facts_wide WHERE id > 0')
),
q20 AS MATERIALIZED (
	SELECT * FROM measure_wide_query(
		'SELECT sum(c11::int8 + c12 + c13 + c14 + c15 + c16 + c17 + c18 + c19 + c20 + c21 + c22 + c23 + c24 + c25 + c26 + c27 + c28 + c29 + c30) FROM facts_wide WHERE id > 0')
)
SELECT
	q3.sum_val = (SELECT sum(((i * 2) % 10000 + 1)::int8 + ((i * 3) % 10000 + 2) + ((i * 4) % 10000 + 3)) FROM generate_series(1, 4000) i) AS q3_exact,
	q3.streams_opened > 0 AND q3.streams_opened < 40 AS q3_streams_bounded,
	q20.streams_opened > q3.streams_opened AND q20.streams_opened < 100 AS q20_scales_with_projected_cols,
	q3.disk_bytes > 0 AND q20.disk_bytes > q3.disk_bytes * 3 AS disk_io_scales_with_projected_cols,
	q3.blocks_read > 0 AND q20.blocks_read > q3.blocks_read AS blocks_scale_with_projected_cols,
	q3.pg_shared_blocks > 0 AND q20.pg_shared_blocks > q3.pg_shared_blocks * 2 AS pg_blocks_scale_with_projected_cols
FROM q3, q20;

-- Point / range filter on a wide table also reads exact results
SELECT count(*), sum(c50::int8 + c150) FROM facts_wide WHERE id BETWEEN 1001 AND 2000;
SELECT count(*) AS check_errors FROM sift.check('facts_wide');

-- Parallel 200-column Format 2.1 wide parts (sift_table + sift_col) with selective PREWHERE:
-- verifies Workers Launched >= 1 (parallel_leader_participation = off), Granules Pruned > 0,
-- streams_opened and disk_bytes_read strictly proportional to projected columns (3 cols << 20 cols),
-- and 0-row differential parity vs PG SeqScan.
SET sift.test_limits = 'f2_granule_rows=256';
DO $$
DECLARE
	cols_tbl text := 'id int PRIMARY KEY';
	vals_tbl text := 'i';
	cols_col text := 'id int PRIMARY KEY';
	vals_col text := 'i';
	col_idx_cols text := 'id';
	ext_paths text;
	ext_pool jsonb[];
	obj jsonb;
	k int;
BEGIN
	FOR k IN 1..199 LOOP
		cols_tbl := cols_tbl || format(', c%s int NOT NULL', k);
		vals_tbl := vals_tbl || CASE WHEN k = 1 THEN ', i' ELSE format(', ((i * %s) %% 10000) + %s', (k % 19) + 1, k) END;
	END LOOP;
	EXECUTE format('CREATE TABLE facts_wide_par (%s) USING sift_table WITH (autovacuum_enabled = false)', cols_tbl);
	PERFORM sift.table_set_option('facts_wide_par', 'key_order', 'id');
	EXECUTE format('INSERT INTO facts_wide_par SELECT %s FROM generate_series(1, 8192) i', vals_tbl);

	FOR k IN 1..23 LOOP
		cols_col := cols_col || format(', c%s int NOT NULL', k);
		vals_col := vals_col || CASE WHEN k = 1 THEN ', i' ELSE format(', ((i * %s) %% 10000) + %s', (k % 19) + 1, k) END;
		col_idx_cols := col_idx_cols || format(', c%s', k);
	END LOOP;
	EXECUTE format('CREATE TABLE facts_wide_col (%s, ext jsonb NOT NULL) WITH (autovacuum_enabled = false)', cols_col);
	ext_pool := ARRAY[]::jsonb[];
	FOR k IN 0..255 LOOP
		SELECT jsonb_object_agg(format('c%s', j), ((k * 37 + j * 13) % 10000) + j)
		INTO obj
		FROM generate_series(24, 199) j;
		ext_pool := array_append(ext_pool, obj);
	END LOOP;
	EXECUTE format('INSERT INTO facts_wide_col SELECT %s, ($1)[(i %% 256) + 1] FROM generate_series(1, 8192) i', vals_col)
		USING ext_pool;
	SELECT string_agg(format('ext.c%s int4', j), ', ') INTO ext_paths FROM generate_series(24, 199) j;
	EXECUTE format('CREATE INDEX facts_wide_col_idx ON facts_wide_col USING sift_col (%s, ext) WITH (key_order = ''id'', paths = %L)', col_idx_cols, ext_paths);
END $$;

SELECT sift.promote('facts_wide_par') >= 0 AS par_tbl_promoted;
ANALYZE facts_wide_par, facts_wide_col;
RESET sift.test_limits;
-- Warm id + c1 (+ ext parent on sift_col) once so 3-col vs 20-col measures only disjoint projected payload streams
SELECT count(*) FROM facts_wide_par WHERE id > 0 AND c1 > 0;
SELECT count(*) FROM facts_wide_col WHERE id > 0 AND c1 > 0 AND (ext->>'c24')::int4 >= 0;

SELECT
	bool_and(hdr_version = 2 AND (fmt21_flags & 1) = 1 AND desc_f21) AS par_tbl_all_wide_21
FROM sift._test_f2_part_versions('facts_wide_par');
SELECT
	bool_and(hdr_version = 2 AND (fmt21_flags & 1) = 1 AND desc_f21) AS par_col_all_wide_21
FROM sift._test_f2_part_versions('facts_wide_col_idx');

CREATE FUNCTION measure_par_wide(q text)
RETURNS TABLE(
	workers_launched int4,
	granules_pruned int8,
	streams_opened int8,
	disk_bytes int8,
	blocks_read int8
) LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	io record;
BEGIN
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_col_scan = on;
	SET LOCAL enable_indexscan = on;
	SET LOCAL enable_bitmapscan = on;
	SET LOCAL enable_indexonlyscan = on;
	-- Pin 1 worker (leader off) so per-worker cold wide_blk_lru reads are 1:1 across p3 and p20; par_wide_diff tests 2 workers
	SET LOCAL max_parallel_workers_per_gather = 1;
	SET LOCAL parallel_leader_participation = off;
	SET LOCAL parallel_setup_cost = 0;
	SET LOCAL parallel_tuple_cost = 0;
	SET LOCAL min_parallel_table_scan_size = 0;
	SET LOCAL sift.test_agg_par_min_rows = 0;
	SET LOCAL jit = off;

	PERFORM * FROM wide_io_stats(true);
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
	SELECT * INTO io FROM wide_io_stats(false);
	streams_opened := io.streams_opened;
	disk_bytes := io.disk_bytes_read;
	blocks_read := io.blocks_read;

	WITH RECURSIVE nodes(n) AS (
		SELECT j->0->'Plan'
		UNION ALL
		SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
	)
	SELECT
		COALESCE(max((n->>'Workers Launched')::int4) FILTER (WHERE n->>'Node Type' IN ('Gather', 'Gather Merge')), 0),
		COALESCE(sum(COALESCE((n->'Sift'->'Granules'->>'Pruned By Zone Map')::int8, 0) +
		             COALESCE((n->'Sift'->'Granules'->>'Pruned By Skip Index')::int8, 0)), 0)
	INTO workers_launched, granules_pruned
	FROM nodes;
	RETURN NEXT;
END $$;

CREATE FUNCTION par_wide_diff(q text) RETURNS int8 LANGUAGE plpgsql AS $$
DECLARE
	d int8;
BEGIN
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_col_scan = on;
	SET LOCAL max_parallel_workers_per_gather = 2;
	SET LOCAL parallel_leader_participation = off;
	SET LOCAL parallel_setup_cost = 0;
	SET LOCAL parallel_tuple_cost = 0;
	SET LOCAL min_parallel_table_scan_size = 0;
	SET LOCAL sift.test_agg_par_min_rows = 0;
	SET LOCAL jit = off;
	EXECUTE 'CREATE TEMP TABLE _par_sift ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexonlyscan = off;
	SET LOCAL max_parallel_workers_per_gather = 0;
	EXECUTE 'CREATE TEMP TABLE _par_pg ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO d FROM (
		(TABLE _par_sift EXCEPT ALL TABLE _par_pg)
		UNION ALL
		(TABLE _par_pg EXCEPT ALL TABLE _par_sift)
	) diff;
	DROP TABLE _par_sift, _par_pg;
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_col_scan = on;
	SET LOCAL enable_indexscan = on;
	SET LOCAL enable_bitmapscan = on;
	SET LOCAL enable_indexonlyscan = on;
	RETURN d;
END $$;

-- Parallel 200-col sift_table: 3 projected cols vs 20 projected cols on disjoint uncached streams + selective PREWHERE
WITH
p3 AS MATERIALIZED (
	SELECT * FROM measure_par_wide(
		'SELECT (id % 8) AS grp, count(*) AS n, sum(c31::int8 + c32 + c33) AS s FROM facts_wide_par WHERE c1 BETWEEN 2049 AND 4096 GROUP BY 1')
),
p20 AS MATERIALIZED (
	SELECT * FROM measure_par_wide(
		'SELECT (id % 8) AS grp, count(*) AS n, sum(c41::int8 + c42 + c43 + c44 + c45 + c46 + c47 + c48 + c49 + c50 + c51 + c52 + c53 + c54 + c55 + c56 + c57 + c58 + c59 + c60) AS s FROM facts_wide_par WHERE c1 BETWEEN 2049 AND 4096 GROUP BY 1')
)
SELECT
	p3.workers_launched >= 1 AND p20.workers_launched >= 1 AS par_tbl_workers_ok,
	p3.granules_pruned > 0 AND p20.granules_pruned > 0 AS par_tbl_pruned_ok,
	p3.streams_opened > 0 AND p3.streams_opened < 40 AND p20.streams_opened > (p3.streams_opened * 3) / 2 AS par_tbl_streams_proportional,
	p3.disk_bytes > 0 AND p20.disk_bytes > p3.disk_bytes AND p20.blocks_read > p3.blocks_read * 2 AS par_tbl_disk_bytes_proportional,
	par_wide_diff('SELECT (id % 8) AS grp, count(*) AS n, sum(c31::int8 + c32 + c33) AS s FROM facts_wide_par WHERE c1 BETWEEN 2049 AND 4096 GROUP BY 1') = 0
	AND par_wide_diff('SELECT (id % 8) AS grp, count(*) AS n, sum(c41::int8 + c42 + c43 + c44 + c45 + c46 + c47 + c48 + c49 + c50 + c51 + c52 + c53 + c54 + c55 + c56 + c57 + c58 + c59 + c60) AS s FROM facts_wide_par WHERE c1 BETWEEN 2049 AND 4096 GROUP BY 1') = 0 AS par_tbl_parity_ok
FROM p3, p20;

-- Parallel 200-col sift_col: 3 projected cols vs 20 projected cols on disjoint uncached streams + selective PREWHERE
WITH
p3 AS MATERIALIZED (
	SELECT * FROM measure_par_wide(
		'SELECT (id % 8) AS grp, count(*) AS n, sum((ext->>''c31'')::int8 + (ext->>''c32'')::int4 + (ext->>''c33'')::int4) AS s FROM facts_wide_col WHERE c1 BETWEEN 2049 AND 4096 GROUP BY 1')
),
p20 AS MATERIALIZED (
	SELECT * FROM measure_par_wide(
		'SELECT (id % 8) AS grp, count(*) AS n, sum((ext->>''c41'')::int8 + (ext->>''c42'')::int4 + (ext->>''c43'')::int4 + (ext->>''c44'')::int4 + (ext->>''c45'')::int4 + (ext->>''c46'')::int4 + (ext->>''c47'')::int4 + (ext->>''c48'')::int4 + (ext->>''c49'')::int4 + (ext->>''c50'')::int4 + (ext->>''c51'')::int4 + (ext->>''c52'')::int4 + (ext->>''c53'')::int4 + (ext->>''c54'')::int4 + (ext->>''c55'')::int4 + (ext->>''c56'')::int4 + (ext->>''c57'')::int4 + (ext->>''c58'')::int4 + (ext->>''c59'')::int4 + (ext->>''c60'')::int4) AS s FROM facts_wide_col WHERE c1 BETWEEN 2049 AND 4096 GROUP BY 1')
)
SELECT
	p3.workers_launched >= 1 AND p20.workers_launched >= 1 AS par_col_workers_ok,
	p3.granules_pruned > 0 AND p20.granules_pruned > 0 AS par_col_pruned_ok,
	p3.streams_opened > 0 AND p3.streams_opened < 40 AND p20.streams_opened > (p3.streams_opened * 3) / 2 AS par_col_streams_proportional,
	p3.disk_bytes > 0 AND p20.disk_bytes > p3.disk_bytes AND p20.blocks_read > p3.blocks_read * 2 AS par_col_disk_bytes_proportional,
	par_wide_diff('SELECT (id % 8) AS grp, count(*) AS n, sum((ext->>''c31'')::int8 + (ext->>''c32'')::int4 + (ext->>''c33'')::int4) AS s FROM facts_wide_col WHERE c1 BETWEEN 2049 AND 4096 GROUP BY 1') = 0
	AND par_wide_diff('SELECT (id % 8) AS grp, count(*) AS n, sum((ext->>''c41'')::int8 + (ext->>''c42'')::int4 + (ext->>''c43'')::int4 + (ext->>''c44'')::int4 + (ext->>''c45'')::int4 + (ext->>''c46'')::int4 + (ext->>''c47'')::int4 + (ext->>''c48'')::int4 + (ext->>''c49'')::int4 + (ext->>''c50'')::int4 + (ext->>''c51'')::int4 + (ext->>''c52'')::int4 + (ext->>''c53'')::int4 + (ext->>''c54'')::int4 + (ext->>''c55'')::int4 + (ext->>''c56'')::int4 + (ext->>''c57'')::int4 + (ext->>''c58'')::int4 + (ext->>''c59'')::int4 + (ext->>''c60'')::int4) AS s FROM facts_wide_col WHERE c1 BETWEEN 2049 AND 4096 GROUP BY 1') = 0 AS par_col_parity_ok
FROM p3, p20;

SELECT count(*) AS par_tbl_check_errors FROM sift.check('facts_wide_par');
SELECT count(*) AS par_col_check_errors FROM sift.check('facts_wide_col_idx');

DROP TABLE facts_wide_par, facts_wide_col, facts_wide;
DROP FUNCTION par_wide_diff(text);
DROP FUNCTION measure_par_wide(text);
DROP FUNCTION measure_wide_query(text);
DROP FUNCTION meta_compat_flags(regclass);
DROP FUNCTION wide_part_bytes(regclass);
DROP FUNCTION wide_io_stats(bool);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
