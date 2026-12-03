-- Track P1-B: sift_table PREWHERE / lazy-filter / SEC_SKIP_INDEX / SEC_POINT / sparse-decode parity and explicit skip_index/KLL budget exemption.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;

CREATE FUNCTION pg_temp.sift_metrics(q text, OUT blocks bigint, OUT scanned bigint, OUT pruned_zone bigint, OUT pruned_skip bigint, OUT point_rows bigint, OUT parity bool)
LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	n jsonb;
	a text;
	b text;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
	SELECT x INTO n FROM jsonb_path_query(j, 'lax $.** ? (exists(@."Sift"))') x LIMIT 1;
	IF n IS NULL THEN
		RAISE EXCEPTION 'Expected Sift plan node in EXPLAIN JSON: %', j;
	END IF;
	blocks := coalesce((n->>'Shared Hit Blocks')::bigint, 0) + coalesce((n->>'Shared Read Blocks')::bigint, 0);
	scanned := coalesce((n->'Sift'->'Granules'->>'Scanned')::bigint, 0);
	pruned_zone := coalesce((n->'Sift'->'Granules'->>'Pruned By Zone Map')::bigint, 0);
	pruned_skip := coalesce((n->'Sift'->'Granules'->>'Pruned By Skip Index')::bigint, 0);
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
	blocks < :wide_full_blocks AS wide_selective_fewer_blocks
FROM pg_temp.sift_metrics(
	'SELECT count(*), sum(metric_a), max(m01), max(m02), max(m03), max(m04), max(m05), max(m06), max(m07), max(m08), max(m09), max(m10), max(m11), max(m12) FROM facts WHERE id = 12345 AND metric_a = 485');

-- Selective PREWHERE matching 0 rows skips loading all 12 payload columns and their dictionaries.
SELECT
	parity AS wide_empty_parity,
	blocks < :wide_full_blocks / 2 AS wide_empty_fewer_blocks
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

DROP TABLE pdel_tbl, col_sk, facts, metrics;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET client_min_messages;
