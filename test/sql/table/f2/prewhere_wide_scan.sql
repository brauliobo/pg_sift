-- Track P1-B: sift_table PREWHERE / lazy-filter / SEC_SKIP_INDEX / SEC_POINT / sparse-decode parity and explicit skip_index/KLL budget exemption.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;

CREATE FUNCTION pg_temp.wide_io_stats(reset bool)
RETURNS TABLE(blocks_read int8, disk_bytes_read int8, raw_bytes_served int8, streams_opened int8,
              cache_hits int8, cache_misses int8)
AS 'pg_sift', 'sift_test_wide_io_stats' LANGUAGE C STRICT;

CREATE FUNCTION pg_temp.sift_metrics(q text, OUT blocks bigint, OUT scanned bigint, OUT pruned_zone bigint, OUT pruned_skip bigint, OUT point_rows bigint, OUT parity bool)
LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	n jsonb;
	a text;
	b text;
BEGIN
	SET LOCAL sift.agg_force = on;
	PERFORM pg_temp.wide_io_stats(true);
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
	RESET sift.agg_force;
	SELECT x INTO n FROM jsonb_path_query(j, 'lax $.** ? (exists(@."Sift"))') x LIMIT 1;
	IF n IS NULL THEN
		RAISE EXCEPTION 'Expected Sift plan node in EXPLAIN JSON: %', j;
	END IF;
	SELECT blocks_read INTO blocks FROM pg_temp.wide_io_stats(false);
	scanned := coalesce((n->'Sift'->'Granules'->>'Scanned')::bigint, 0);
	pruned_zone := coalesce((n->'Sift'->'Granules'->>'Pruned By Zone Map')::bigint, 0);
	pruned_skip := coalesce((n->'Sift'->'Granules'->>'Pruned By Skip Index')::bigint, 0) +
		coalesce((n->'Sift'->'Granules'->>'Pruned By Bloom Filter')::bigint, 0);
	point_rows := coalesce((n->'Sift'->'Granules'->>'Rows From Point Lookups')::bigint, 0);
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO b;
	RESET sift.enable_agg;
	parity := a = b;
END $$;

-- 1. Wide 100-column sift_table with selective filter + late materialization + SEC_POINT + SEC_SKIP_INDEX + DML + schema evolution.
DO $$
DECLARE
	cols text;
BEGIN
	SELECT string_agg(format('m%s text NOT NULL', lpad(i::text, 2, '0')), ', ') INTO cols FROM generate_series(1, 93) i;
	EXECUTE format(
		'CREATE TABLE facts (id int NOT NULL, entity_id int NOT NULL, event_date date NOT NULL, k_code int NOT NULL, dim_tag text NOT NULL, dim_note text NOT NULL, metric_a int NOT NULL, %s) USING sift_table WITH (autovacuum_enabled = false)',
		cols);
END $$;

SELECT sift.table_set_option('facts', 'key_order', 'event_date, id') IS NOT NULL AS key_order_set;
SELECT sift.table_set_option('facts', 'skip_index', 'k_code: bloom, dim_tag: bloom, dim_note: trigram') IS NOT NULL AS skip_index_set;
SELECT sift.table_set_option('facts', 'sketches', 'kll(metric_a)') IS NOT NULL AS sketches_set;

SET work_mem = '128MB';
DO $$
DECLARE
	vals text;
BEGIN
	SELECT string_agg(
		CASE
			WHEN i <= 20 THEN format('repeat(md5(((g %% 150) + %s)::text), 2) || ''_'' || ((g * 17 + %s) %% 500)', i, i)
			ELSE format('''v%s_'' || (g %% 20)', lpad(i::text, 2, '0'))
		END,
		', ')
	INTO vals
	FROM generate_series(1, 93) i;
	EXECUTE format(
		'INSERT INTO facts SELECT g, g * 7 + 3, DATE ''2025-01-01'' + ((g - 1) %% 30), ((g * 7919) %% 8000) * 2, ''tag_'' || (g %% 10000), CASE WHEN g = 12345 THEN ''alpha_needle_99_omega'' ELSE ''generic_note_'' || (g %% 4000) END, (g * 13) %% 10000, %s FROM generate_series(1, 20000) g',
		vals);
END $$;
RESET work_mem;

VACUUM (FREEZE, ANALYZE) facts;

-- Confirm SEC_POINT, SEC_SKIP_INDEX, and SEC_KLL were built on the 100-col sift_table.
SELECT
	EXISTS (SELECT 1 FROM sift.index_choices('facts') WHERE choice = 'point_directory') AS facts_has_point_dir,
	EXISTS (SELECT 1 FROM sift.index_choices('facts') WHERE choice = 'skip_index') AS facts_has_skip_index,
	EXISTS (SELECT 1 FROM sift.index_choices('facts') WHERE choice = 'sketches') AS facts_has_sketches;

-- Baseline full-scan blocks when projecting 12 payload columns across all rows.
SELECT blocks AS wide_full_blocks
FROM pg_temp.sift_metrics(
	'SELECT count(*), sum(metric_a), max(m01), max(m02), max(m03), max(m04), max(m05), max(m06), max(m07), max(m08), max(m09), max(m10), max(m11), max(m12) FROM facts WHERE metric_a >= 0') \gset

-- Selective query matching 1 row across a 100-col wide table projecting 12 payload cols:
-- late materialization skips loading payload cols on non-matching granules and sparse-decodes the 1 matching row.
SELECT
	parity AS wide_selective_parity,
	:wide_full_blocks > 0 AND blocks > 0 AND blocks < :wide_full_blocks AS wide_selective_fewer_blocks
FROM pg_temp.sift_metrics(
	'SELECT count(*), sum(metric_a), max(m01), max(m02), max(m03), max(m04), max(m05), max(m06), max(m07), max(m08), max(m09), max(m10), max(m11), max(m12) FROM facts WHERE id = 12345 AND metric_a = 485');

-- Selective PREWHERE matching 0 rows skips loading all 12 payload columns and their dictionaries.
SELECT
	parity AS wide_empty_parity,
	:wide_full_blocks > 0 AND blocks > 0 AND blocks < :wide_full_blocks / 2 AS wide_empty_fewer_blocks
FROM pg_temp.sift_metrics(
	'SELECT count(*), sum(metric_a), max(m01), max(m02), max(m03), max(m04), max(m05), max(m06), max(m07), max(m08), max(m09), max(m10), max(m11), max(m12) FROM facts WHERE id = 12345 AND metric_a = 999');

-- Point lookup on high-cardinality non-sort column entity_id: SEC_POINT active on sift_table.
SELECT
	parity AS point_parity,
	point_rows > 0 AS point_dir_hit
FROM pg_temp.sift_metrics(
	'SELECT count(*), sum(metric_a), max(m93) FROM facts WHERE entity_id = 86418');

-- Skip-index bloom pruning on absent in-range k_code (all stored k_code are even, 1501 is odd inside [min, max]).
SELECT
	parity AS bloom_parity,
	pruned_skip > 0 AS bloom_pruned_granules,
	scanned = 0 AS bloom_zero_scanned
FROM pg_temp.sift_metrics(
	'SELECT count(*), sum(metric_a) FROM facts WHERE k_code = 1501');

-- Preserve MVCC / col_delta / delvec / schema-evolution parity.
DELETE FROM facts WHERE entity_id = 86418;
UPDATE facts SET metric_a = 424242, m93 = 'patched_val' WHERE id = 500;
ALTER TABLE facts ADD COLUMN m_added int DEFAULT 11;

SELECT
	parity AS dml_point_parity
FROM pg_temp.sift_metrics(
	'SELECT count(*), sum(metric_a), max(m93), sum(m_added) FROM facts WHERE entity_id = 86418');

SELECT
	parity AS dml_delta_parity
FROM pg_temp.sift_metrics(
	'SELECT count(*), sum(metric_a), max(m93), sum(m_added) FROM facts WHERE metric_a = 424242');

-- 2. Explicit skip_index and sketches='kll(...)' survive auto-budget cap on a small narrow sift_table (< 16384 / 32768 rows).
CREATE TABLE metrics (
	id int NOT NULL,
	k_code int NOT NULL,
	dim_tag text NOT NULL,
	dim_note text NOT NULL,
	metric_val int NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);

SELECT sift.table_set_option('metrics', 'skip_index', 'k_code: bloom, dim_tag: bloom, dim_note: trigram') IS NOT NULL AS small_skip_set;
SELECT sift.table_set_option('metrics', 'sketches', 'kll(metric_val(k = 64))') IS NOT NULL AS small_kll_set;

INSERT INTO metrics
SELECT g, ((g * 7919) % 3000) * 2, 'k_' || (g % 3000), CASE WHEN g = 2500 THEN 'find_rare_token_77' ELSE 'plain_row_' || g END, ((g * 7919) % 4096)
FROM generate_series(1, 4096) g;

VACUUM (FREEZE, ANALYZE) metrics;

SELECT
	EXISTS (SELECT 1 FROM sift.index_choices('metrics') WHERE choice = 'skip_index') AS small_skip_survived_budget,
	EXISTS (SELECT 1 FROM sift.index_choices('metrics') WHERE choice = 'sketches') AS small_kll_survived_budget;

SELECT
	parity AS small_bloom_parity,
	pruned_skip > 0 AS small_bloom_pruned,
	scanned = 0 AS small_bloom_zero_scanned
FROM pg_temp.sift_metrics(
	'SELECT count(*), sum(metric_val) FROM metrics WHERE k_code = 1501');

-- 3. sift_col explicit skip_index DDL survives small-table auto-budget cap and compaction.
CREATE TABLE col_sk (
	id int NOT NULL,
	k_code int NOT NULL,
	dim_note text NOT NULL,
	metric_val int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO col_sk
SELECT g, ((g * 7919) % 3000) * 2,
	CASE WHEN g = 2500 THEN 'find_rare_token_77' ELSE 'plain_row_' || g END,
	(g * 13) % 4096
FROM generate_series(1, 4096) g;

CREATE INDEX col_sk_idx ON col_sk USING sift_col (id, k_code, dim_note, metric_val)
	WITH (key_order = 'id', skip_index = 'k_code: bloom, dim_note: trigram');

SELECT EXISTS (SELECT 1 FROM sift.index_choices('col_sk_idx') WHERE choice = 'skip_index') AS col_skip_built;

INSERT INTO col_sk
SELECT g, ((g * 7919) % 3000) * 2, 'plain_row_' || g, (g * 13) % 4096
FROM generate_series(4097, 6144) g;

VACUUM (FREEZE, ANALYZE) col_sk;

SELECT EXISTS (SELECT 1 FROM sift.index_choices('col_sk_idx') WHERE choice = 'skip_index') AS col_skip_after_compact;

SELECT
	parity AS col_bloom_parity,
	pruned_skip > 0 AS col_bloom_pruned,
	scanned = 0 AS col_bloom_zero_scanned
FROM pg_temp.sift_metrics(
	'SELECT count(*), sum(metric_val) FROM col_sk WHERE k_code = 1501');

SELECT
	parity AS col_trigram_parity,
	pruned_skip > 0 AS col_trigram_pruned,
	scanned = 0 AS col_trigram_zero_scanned
FROM pg_temp.sift_metrics(
	'SELECT count(*), sum(metric_val) FROM col_sk WHERE dim_note LIKE ''%never_exists_zz9%''');

-- 4. Deferred pdel on sift_table filters deleted rows before undecided qual evaluation (no spurious FEATURE_NOT_SUPPORTED or missed deletes).
CREATE TABLE pdel_tbl (
	id int NOT NULL,
	grp int NOT NULL,
	payload jsonb
) USING sift_table WITH (autovacuum_enabled = false);

SELECT sift.table_set_paths('pdel_tbl', 'payload', 'payload->v int') IS NOT NULL AS pdel_paths_set;

INSERT INTO pdel_tbl
SELECT g, g % 10, CASE WHEN g = 500 THEN '{"v":"not_an_int"}'::jsonb ELSE jsonb_build_object('v', g % 50) END
FROM generate_series(1, 2000) g;

VACUUM (FREEZE, ANALYZE) pdel_tbl;

DELETE FROM pdel_tbl WHERE id = 500;

SELECT parity AS pdel_undecided_parity
FROM pg_temp.sift_metrics(
	'SELECT count(*) FROM pdel_tbl WHERE grp = 0 AND (payload->>''v'')::int = 1');

-- 5. Parallel 104-column wide-table ad-hoc OLAP without rollups (sift_table vs sift_col):
--    asserts Gather/parallel workers launched, PREWHERE/granule pruning (Scanned < total),
--    projected prefetch (Async Read Batches > 0), selective-vs-full user-relation blocks < full/2
--    (via pg_statio_user_tables so CATCACHE_FORCE_RELEASE catalog hits on cassert builds do not obscure I/O),
--    and exact differential parity vs PG SeqScan on BOTH wide_par_tbl and wide_par_col.
CREATE FUNCTION pg_temp.par_wide_explain(q text, total_grans bigint,
	OUT has_gather bool, OUT parallel_sift bool, OUT pruned_grans bool, OUT prefetch_fired bool)
LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	n jsonb;
	scanned bigint;
	aio_batches bigint;
BEGIN
	SET LOCAL max_parallel_workers_per_gather = 2;
	SET LOCAL parallel_leader_participation = off;
	SET LOCAL parallel_setup_cost = 0;
	SET LOCAL parallel_tuple_cost = 0;
	SET LOCAL min_parallel_table_scan_size = 0;
	SET LOCAL min_parallel_index_scan_size = 0;
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
	has_gather := jsonb_path_exists(j, 'lax $.** ? (@."Node Type" == "Gather" && @."Workers Launched" >= 1)');
	SELECT x INTO n FROM jsonb_path_query(j, 'lax $.** ? (exists(@."Sift"))') x LIMIT 1;
	IF n IS NULL THEN
		RAISE EXCEPTION 'Expected Sift plan node in parallel EXPLAIN JSON: %', j;
	END IF;
	parallel_sift := coalesce((n->>'Parallel Aware')::bool, false);
	scanned := coalesce((n->'Sift'->'Granules'->>'Scanned')::bigint, 0);
	pruned_grans := scanned > 0 AND scanned < total_grans;
	aio_batches := coalesce((n->'Sift'->'I/O and Memory'->>'Async Read Batches')::bigint, 0);
	prefetch_fired := aio_batches > 0;
END $$;

CREATE FUNCTION pg_temp.par_wide_parity(q text) RETURNS bool
LANGUAGE plpgsql AS $$
DECLARE
	a text;
	b text;
BEGIN
	SET LOCAL max_parallel_workers_per_gather = 2;
	SET LOCAL parallel_leader_participation = off;
	SET LOCAL parallel_setup_cost = 0;
	SET LOCAL parallel_tuple_cost = 0;
	SET LOCAL min_parallel_table_scan_size = 0;
	SET LOCAL min_parallel_index_scan_size = 0;
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexonlyscan = off;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO b;
	RETURN a = b;
END $$;

DO $$
DECLARE
	cols_tbl text;
	cols_col text;
BEGIN
	SELECT string_agg(format('m%s text NOT NULL', lpad(i::text, 2, '0')), ', ') INTO cols_tbl FROM generate_series(1, 98) i;
	SELECT string_agg(format('m%s text NOT NULL', lpad(i::text, 2, '0')), ', ') INTO cols_col FROM generate_series(1, 12) i;
	EXECUTE format(
		'CREATE TABLE wide_par_tbl (id int NOT NULL, entity_id int NOT NULL, event_date date NOT NULL, k_code int NOT NULL, dim_tag text NOT NULL, metric_a int NOT NULL, %s) USING sift_table WITH (autovacuum_enabled = false)',
		cols_tbl);
	EXECUTE format(
		'CREATE TABLE wide_par_col (id int NOT NULL, entity_id int NOT NULL, event_date date NOT NULL, k_code int NOT NULL, dim_tag text NOT NULL, metric_a int NOT NULL, %s, ext jsonb NOT NULL) WITH (autovacuum_enabled = false)',
		cols_col);
END $$;

SELECT sift.table_set_option('wide_par_tbl', 'key_order', 'event_date, id') IS NOT NULL AS wide_par_key_order_set;
SELECT sift.table_set_option('wide_par_tbl', 'skip_index', 'k_code: bloom') IS NOT NULL AS wide_par_skip_set;

SET work_mem = '128MB';
SET maintenance_work_mem = '128MB';
DO $$
DECLARE
	vals text;
	ext_paths text;
	ext_pool jsonb[];
	k int;
	obj jsonb;
BEGIN
	PERFORM sift.table_set_option('wide_par_tbl', 'time_slice', '5 days');
	SELECT string_agg(
		CASE
			WHEN i <= 12 THEN format('repeat(md5(((g %% 400) + %s)::text), 2) || ''_'' || (g %% 1000)', i)
			ELSE format('''v%s_'' || (g %% 20)', lpad(i::text, 2, '0'))
		END,
		', ')
	INTO vals
	FROM generate_series(1, 98) i;
	EXECUTE format(
		'INSERT INTO wide_par_tbl SELECT g, g * 7 + 3, DATE ''2025-01-01'' + ((g - 1) %% 60), ((g * 7919) %% 8000) * 2, ''tag_'' || (g %% 2000), (g * 13) %% 10000, %s FROM generate_series(1, 48000) g',
		vals);
	ext_pool := ARRAY[]::jsonb[];
	FOR k IN 0..19 LOOP
		SELECT jsonb_object_agg(format('m%s', lpad(i::text, 2, '0')), format('v%s_%s', lpad(i::text, 2, '0'), k))
		INTO obj
		FROM generate_series(13, 98) i;
		ext_pool := array_append(ext_pool, obj);
	END LOOP;
	EXECUTE
		'INSERT INTO wide_par_col SELECT id, entity_id, event_date, k_code, dim_tag, metric_a, m01, m02, m03, m04, m05, m06, m07, m08, m09, m10, m11, m12, ($1)[(id % 20) + 1] FROM wide_par_tbl'
		USING ext_pool;
	SELECT string_agg(format('ext.m%s text', lpad(i::text, 2, '0')), ', ') INTO ext_paths FROM generate_series(13, 98) i;
	EXECUTE format(
		'CREATE INDEX wide_par_col_idx ON wide_par_col USING sift_col (id, entity_id, event_date, k_code, dim_tag, metric_a, m01, m02, m03, m04, m05, m06, m07, m08, m09, m10, m11, m12, ext) WITH (key_order = ''event_date, id'', skip_index = ''k_code: bloom'', time_slice = ''5 days'', paths = %L)',
		ext_paths);
END $$;
RESET maintenance_work_mem;
RESET work_mem;

VACUUM (FREEZE, ANALYZE) wide_par_tbl, wide_par_col;

SELECT sum(granules) AS tbl_total_grans FROM sift.parts('wide_par_tbl') \gset
SELECT sum(granules) AS col_total_grans FROM sift.parts('wide_par_col_idx') \gset

CREATE TEMP VIEW par_wide_io AS
SELECT relid,
       coalesce(heap_blks_read, 0) + coalesce(heap_blks_hit, 0) +
       coalesce(idx_blks_read, 0) + coalesce(idx_blks_hit, 0) AS blocks
FROM pg_statio_user_tables;

-- Full-scan parallel baselines projecting all 12 payload columns across all rows.
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT blocks AS io_before FROM par_wide_io WHERE relid = 'wide_par_tbl'::regclass \gset
SELECT * FROM pg_temp.par_wide_explain(
	'SELECT event_date, count(*), sum(metric_a), max(m01), max(m02), max(m03), max(m04), max(m05), max(m06), max(m07), max(m08), max(m09), max(m10), max(m11), max(m12) FROM wide_par_tbl WHERE metric_a >= 0 GROUP BY event_date',
	:tbl_total_grans) \g /dev/null
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT blocks - :io_before AS tbl_par_full_blocks FROM par_wide_io WHERE relid = 'wide_par_tbl'::regclass \gset
SELECT pg_temp.par_wide_parity(
	'SELECT event_date, count(*), sum(metric_a), max(m01), max(m02), max(m03), max(m04), max(m05), max(m06), max(m07), max(m08), max(m09), max(m10), max(m11), max(m12) FROM wide_par_tbl WHERE metric_a >= 0 GROUP BY event_date') AS tbl_full_parity;

SELECT pg_stat_force_next_flush() \g /dev/null
SELECT blocks AS io_before FROM par_wide_io WHERE relid = 'wide_par_col'::regclass \gset
SELECT * FROM pg_temp.par_wide_explain(
	'SELECT event_date, count(*), sum(metric_a), max(m01), max(m02), max(m03), max(m04), max(m05), max(m06), max(m07), max(m08), max(m09), max(m10), max(m11), max(m12) FROM wide_par_col WHERE metric_a >= 0 GROUP BY event_date',
	:col_total_grans) \g /dev/null
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT blocks - :io_before AS col_par_full_blocks FROM par_wide_io WHERE relid = 'wide_par_col'::regclass \gset
SELECT pg_temp.par_wide_parity(
	'SELECT event_date, count(*), sum(metric_a), max(m01), max(m02), max(m03), max(m04), max(m05), max(m06), max(m07), max(m08), max(m09), max(m10), max(m11), max(m12) FROM wide_par_col WHERE metric_a >= 0 GROUP BY event_date') AS col_full_parity;

-- Selective parallel PREWHERE projecting 12 payload columns on 104-column sift_table and 104-column sift_col.
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT blocks AS io_before FROM par_wide_io WHERE relid = 'wide_par_tbl'::regclass \gset
SELECT has_gather AS tbl_gather,
       parallel_sift AS tbl_parallel_sift,
       pruned_grans AS tbl_pruned_grans,
       prefetch_fired AS tbl_prefetch_fired
FROM pg_temp.par_wide_explain(
	'SELECT event_date, count(*), sum(metric_a), max(m01), max(m02), max(m03), max(m04), max(m05), max(m06), max(m07), max(m08), max(m09), max(m10), max(m11), max(m12) FROM wide_par_tbl WHERE event_date BETWEEN DATE ''2025-01-10'' AND DATE ''2025-01-24'' AND metric_a < 2500 GROUP BY event_date',
	:tbl_total_grans) \gset
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT blocks - :io_before AS tbl_par_sel_blocks FROM par_wide_io WHERE relid = 'wide_par_tbl'::regclass \gset
SELECT :'tbl_gather'::bool AS tbl_gather,
       :'tbl_parallel_sift'::bool AS tbl_parallel_sift,
       :'tbl_pruned_grans'::bool AS tbl_pruned_grans,
       :'tbl_prefetch_fired'::bool AS tbl_prefetch_fired,
       :tbl_par_sel_blocks > 0 AND :tbl_par_sel_blocks < :tbl_par_full_blocks / 2 AS tbl_blocks_under_half,
       pg_temp.par_wide_parity(
        'SELECT event_date, count(*), sum(metric_a), max(m01), max(m02), max(m03), max(m04), max(m05), max(m06), max(m07), max(m08), max(m09), max(m10), max(m11), max(m12) FROM wide_par_tbl WHERE event_date BETWEEN DATE ''2025-01-10'' AND DATE ''2025-01-24'' AND metric_a < 2500 GROUP BY event_date') AS tbl_parity;

SELECT pg_stat_force_next_flush() \g /dev/null
SELECT blocks AS io_before FROM par_wide_io WHERE relid = 'wide_par_col'::regclass \gset
SELECT has_gather AS col_gather,
       parallel_sift AS col_parallel_sift,
       pruned_grans AS col_pruned_grans,
       prefetch_fired AS col_prefetch_fired
FROM pg_temp.par_wide_explain(
	'SELECT event_date, count(*), sum(metric_a), max(m01), max(m02), max(m03), max(m04), max(m05), max(m06), max(m07), max(m08), max(m09), max(m10), max(m11), max(m12) FROM wide_par_col WHERE event_date BETWEEN DATE ''2025-01-10'' AND DATE ''2025-01-24'' AND metric_a < 2500 GROUP BY event_date',
	:col_total_grans) \gset
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT blocks - :io_before AS col_par_sel_blocks FROM par_wide_io WHERE relid = 'wide_par_col'::regclass \gset
SELECT :'col_gather'::bool AS col_gather,
       :'col_parallel_sift'::bool AS col_parallel_sift,
       :'col_pruned_grans'::bool AS col_pruned_grans,
       :'col_prefetch_fired'::bool AS col_prefetch_fired,
       :col_par_sel_blocks > 0 AND :col_par_sel_blocks < :col_par_full_blocks / 2 AS col_blocks_under_half,
       pg_temp.par_wide_parity(
        'SELECT event_date, count(*), sum(metric_a), max(m01), max(m02), max(m03), max(m04), max(m05), max(m06), max(m07), max(m08), max(m09), max(m10), max(m11), max(m12) FROM wide_par_col WHERE event_date BETWEEN DATE ''2025-01-10'' AND DATE ''2025-01-24'' AND metric_a < 2500 GROUP BY event_date') AS col_parity;
DROP VIEW par_wide_io;

-- Cross-storage parity: parallel sift_table result equals heap SeqScan on wide_par_col.
BEGIN;
SET LOCAL max_parallel_workers_per_gather = 2;
SET LOCAL parallel_setup_cost = 0;
SET LOCAL parallel_tuple_cost = 0;
SET LOCAL min_parallel_table_scan_size = 0;
CREATE TEMP TABLE _res_tbl ON COMMIT DROP AS
SELECT event_date, count(*) AS n, sum(metric_a) AS s, max(m01) AS x1, max(m12) AS x12
FROM wide_par_tbl
WHERE event_date BETWEEN DATE '2025-01-10' AND DATE '2025-01-24' AND metric_a < 2500
GROUP BY event_date;
SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_col_scan = off;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_indexonlyscan = off;
CREATE TEMP TABLE _res_heap ON COMMIT DROP AS
SELECT event_date, count(*) AS n, sum(metric_a) AS s, max(m01) AS x1, max(m12) AS x12
FROM wide_par_col
WHERE event_date BETWEEN DATE '2025-01-10' AND DATE '2025-01-24' AND metric_a < 2500
GROUP BY event_date;
SELECT (SELECT md5(string_agg(r::text, '|' ORDER BY event_date)) FROM _res_tbl r)
     = (SELECT md5(string_agg(r::text, '|' ORDER BY event_date)) FROM _res_heap r) AS tbl_vs_heap_parity;
COMMIT;

DROP TABLE wide_par_tbl, wide_par_col, pdel_tbl, col_sk, facts, metrics;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET client_min_messages;
