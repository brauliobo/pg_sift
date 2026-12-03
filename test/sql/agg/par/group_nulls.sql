-- Compute-thread parallel GROUP BY with ~1% NULLs in keys and aggregate columns:
-- must fold all granules on compute threads with 0 serial fallbacks and exact parity vs seqscan.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.agg_force = on;
SET max_parallel_workers = 8;
SET max_parallel_workers_per_gather = 2;
SET work_mem = '128MB';

CREATE TABLE facts (
	id int NOT NULL,
	entity_id int,
	dim_code text COLLATE "C",
	metric_i4 int4,
	metric_i8 int8,
	metric_f8 float8
) WITH (autovacuum_enabled = false);

-- 160,000 rows (~20 granules of 8,192 rows >= SIFT_PAR_ITEMS_MIN=16) with ~1% NULLs in keys & metrics.
-- >256 distinct entity_id values avoid per-granule preagg so every granule runs on compute threads.
INSERT INTO facts
SELECT
	i,
	CASE
		WHEN i % 100 = 0 THEN NULL
		WHEN i % 1000 = 1 THEN 999
		ELSE (i * 37) % 300
	END,
	CASE
		WHEN i % 100 = 7 THEN NULL
		WHEN i % 1000 = 1 THEN 'all_null'
		ELSE 'd_' || ((i * 13) % 300)
	END,
	CASE
		WHEN i % 1000 = 1 OR i % 100 = 13 THEN NULL
		ELSE (i * 17) % 1000 - 500
	END,
	CASE
		WHEN i % 1000 = 1 OR i % 100 = 19 THEN NULL
		ELSE ((i * 7919) % 100000)::int8 * 100000
	END,
	CASE
		WHEN i % 1000 = 1 OR i % 100 = 23 THEN NULL
		ELSE ((i * 29) % 1000)::float8 / 4.0
	END
-- 160K rows yields ~20 granules (>= SIFT_PAR_ITEMS_MIN=16) so compute threads run directly
FROM generate_series(1, 160000) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim_code, metric_i4, metric_i8, metric_f8);
VACUUM (FREEZE, ANALYZE) facts;

-- Force single-process backend (so compute threads run directly, not PG parallel Gather workers)
SET parallel_setup_cost = 10000000;
SET parallel_tuple_cost = 10000000;

CREATE FUNCTION par_check(tag text, q text, OUT threaded bool, OUT replayed bigint, OUT same bool)
LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	got text;
	want text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO j;
	threaded := coalesce(jsonb_path_query_first(j, '$.**."Folded By Threads"')::bigint, 0) > 0;
	replayed := coalesce(jsonb_path_query_first(j, '$.**."Replayed After Threading"')::bigint, 0);
	EXECUTE 'SELECT md5(coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''')) FROM (' || q || ') x' INTO got;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT md5(coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''')) FROM (' || q || ') x' INTO want;
	same := got IS NOT DISTINCT FROM want;
END $$;

CREATE TABLE cases (n serial, tag text, q text);
INSERT INTO cases (tag, q) VALUES
	('int_key_all_aggs',  'SELECT entity_id, count(*) AS c_all, count(metric_i4) AS c_col, sum(metric_i4) AS s_i4, round(avg(metric_i4), 4) AS a_i4, min(metric_i4) AS mn_i4, max(metric_i4) AS mx_i4 FROM facts GROUP BY entity_id'),
	('str_key_i8_aggs',   'SELECT dim_code, count(*) AS c_all, count(metric_i8) AS c_col, sum(metric_i8) AS s_i8, round(avg(metric_i8), 4) AS a_i8, min(metric_i8) AS mn_i8, max(metric_i8) AS mx_i8 FROM facts GROUP BY dim_code'),
	('int_key_f8_aggs',   'SELECT entity_id, count(*) AS c_all, count(metric_f8) AS c_col, round(sum(metric_f8)::numeric, 4) AS s_f8, round(avg(metric_f8)::numeric, 4) AS a_f8, min(metric_f8) AS mn_f8, max(metric_f8) AS mx_f8 FROM facts GROUP BY entity_id'),
	('two_keys_nulls',    'SELECT entity_id, dim_code, count(*) AS c_all, count(metric_i4) AS c_col, sum(metric_i4) AS s_i4, min(metric_i4) AS mn_i4, max(metric_i4) AS mx_i4 FROM facts GROUP BY entity_id, dim_code'),
	('topk_count_nulls',  'SELECT entity_id, count(*) AS c_all, sum(metric_i4) AS s_i4 FROM facts GROUP BY entity_id ORDER BY c_all DESC, entity_id LIMIT 15'),
	('topk_str_nulls',    'SELECT dim_code, count(*) AS c_all, count(metric_i4) AS c_col FROM facts GROUP BY dim_code ORDER BY c_all DESC, dim_code LIMIT 15');

SELECT n, tag, (par_check(tag, q)).* FROM cases ORDER BY n;

-- Non-final int8 GROUP BY key containing both INT64_MAX and NULL under ORDER BY k1, k2 LIMIT k:
-- pgk_cmp must distinguish key 0's NULL bit before comparing key 1.
CREATE TABLE facts_i64 (
	k1 int8,
	k2 int4
) WITH (autovacuum_enabled = false);

INSERT INTO facts_i64
SELECT
	CASE WHEN i % 2 = 0 THEN 9223372036854775807::int8 ELSE NULL END,
	CASE WHEN i % 2 = 0 THEN 1000 + ((i / 2) % 300) ELSE ((i / 2) % 300) END
-- 160K rows (~20 granules) crosses the compute-thread parallel grouped Top-K threshold
FROM generate_series(1, 160000) i;

CREATE INDEX facts_i64_col ON facts_i64 USING sift_col (k1, k2);
VACUUM (FREEZE, ANALYZE) facts_i64;

SELECT tag, (par_check(tag, q)).* FROM (VALUES
	('topk_i64max_vs_null_by_key',   'SELECT k1, k2, count(*) AS c FROM facts_i64 GROUP BY k1, k2 ORDER BY k1, k2 LIMIT 15'),
	('topk_i64max_vs_null_by_count', 'SELECT k1, k2, count(*) AS c FROM facts_i64 GROUP BY k1, k2 ORDER BY c DESC, k1, k2 LIMIT 15')
) AS v(tag, q);

-- Mirror ~1% NULL parallel GROUP BY and INT64_MAX/NULL Top-K parity on sift_table
-- (ParShape.table = spec->is_table). Explicitly force Format 2.0 inside a transaction so
-- Format 1 CI lanes (sift.test_create_format1 = on) exercise the exact same path.
BEGIN;
SET LOCAL sift.test_create_format1 = off;
CREATE TABLE facts_tbl (
	id int NOT NULL,
	entity_id int,
	dim_code text COLLATE "C",
	metric_i4 int4,
	metric_i8 int8,
	metric_f8 float8
) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE facts_i64_tbl (
	k1 int8,
	k2 int4
) USING sift_table WITH (autovacuum_enabled = false);
COMMIT;

INSERT INTO facts_tbl SELECT * FROM facts;
VACUUM (FREEZE, ANALYZE) facts_tbl;

INSERT INTO facts_i64_tbl SELECT * FROM facts_i64;
VACUUM (FREEZE, ANALYZE) facts_i64_tbl;

SELECT n, tag || '_tbl' AS tag, (par_check(tag || '_tbl', replace(q, 'FROM facts', 'FROM facts_tbl'))).*
FROM cases ORDER BY n;

SELECT tag, (par_check(tag, q)).* FROM (VALUES
	('topk_i64max_vs_null_by_key_tbl',   'SELECT k1, k2, count(*) AS c FROM facts_i64_tbl GROUP BY k1, k2 ORDER BY k1, k2 LIMIT 15'),
	('topk_i64max_vs_null_by_count_tbl', 'SELECT k1, k2, count(*) AS c FROM facts_i64_tbl GROUP BY k1, k2 ORDER BY c DESC, k1, k2 LIMIT 15')
) AS v(tag, q);

-- Verify exact EXCEPT ALL parity of sift_table Sift Aggregate against heap PG SeqScan.
SET sift.enable_agg = on;
CREATE TEMP TABLE got_tbl AS
	SELECT entity_id, count(*) AS c_all, count(metric_i4) AS c_col, sum(metric_i4) AS s_i4,
	       round(avg(metric_i4), 4) AS a_i4, min(metric_i4) AS mn_i4, max(metric_i4) AS mx_i4
	FROM facts_tbl GROUP BY entity_id;
SET sift.enable_agg = off;
CREATE TEMP TABLE want_heap AS
	SELECT entity_id, count(*) AS c_all, count(metric_i4) AS c_col, sum(metric_i4) AS s_i4,
	       round(avg(metric_i4), 4) AS a_i4, min(metric_i4) AS mn_i4, max(metric_i4) AS mx_i4
	FROM facts GROUP BY entity_id;
SET sift.enable_agg = on;
SELECT (SELECT count(*) FROM (SELECT * FROM got_tbl EXCEPT ALL SELECT * FROM want_heap) a)
     + (SELECT count(*) FROM (SELECT * FROM want_heap EXCEPT ALL SELECT * FROM got_tbl) b) AS heap_except_all_diff;
DROP TABLE got_tbl, want_heap;

DROP FUNCTION par_check(text, text);
DROP TABLE cases, facts, facts_i64, facts_tbl, facts_i64_tbl;
