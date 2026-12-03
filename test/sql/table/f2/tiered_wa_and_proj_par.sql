-- Pillar 2 & 4 regression gate (Format 2.0):
--   1. sift_table tiered compaction write amplification <= 3.5x (strictly < 6x) across
--      9 ascending INSERT waves + promote + VACUUM (FREEZE) + table_maintain / merge,
--      with skip_index bloom pruning active after compaction.
--   2. SIFT_PROJ_AGG planner costing under default settings with BOTH
--      max_parallel_workers_per_gather = 0 and max_parallel_workers_per_gather = 2
--      (parallel_setup_cost = 0): selects Projection: by_ent_dim with Base Parts Read = 0
--      and stays cleanly single-process (no redundant Gather over projection).
--   3. Exact EXCEPT ALL parity vs PG SeqScan on NULL keys, NULL measures,
--      INT64_MAX / INT64_MIN min/max, narrow col_delta UPDATE + DELETE + post-merge
--      compaction, and sift.check('facts', true) = 0.
\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE FUNCTION pg_temp.proj_plan_check(q text)
RETURNS TABLE(proj text, has_gather bool, base_parts bigint, proj_parts bigint)
LANGUAGE plpgsql AS $$
DECLARE
	p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	proj := jsonb_path_query_first(p, '$.**."Projection"') #>> '{}';
	has_gather := jsonb_path_exists(p, '$.**."Node Type" ? (@ == "Gather" || @ == "Gather Merge")');
	base_parts := coalesce((jsonb_path_query_first(p, '$.**."Base Parts Read"') #>> '{}')::bigint, -1);
	proj_parts := coalesce((jsonb_path_query_first(p, '$.**."Projection Parts Used"') #>> '{}')::bigint, 0);
	RETURN NEXT;
END $$;

CREATE FUNCTION pg_temp.skip_pruned(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
	p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	RETURN coalesce((jsonb_path_query_first(p, '$.**."Pruned By Skip Index"') #>> '{}')::bigint, 0);
END $$;

CREATE FUNCTION pg_temp.parity_diff(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
	d bigint;
BEGIN
	EXECUTE 'CREATE TEMP TABLE _got ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL max_parallel_workers_per_gather = 0;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexonlyscan = off;
	EXECUTE 'CREATE TEMP TABLE _want ON COMMIT DROP AS ' || q;
	SELECT (SELECT count(*) FROM (SELECT * FROM _got EXCEPT ALL SELECT * FROM _want) a)
	     + (SELECT count(*) FROM (SELECT * FROM _want EXCEPT ALL SELECT * FROM _got) b)
	INTO d;
	DROP TABLE _got, _want;
	RETURN d;
END $$;

CREATE TABLE facts (
	id bigint,
	entity_id int,
	dim_id int,
	metric_a bigint,
	metric_b int
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('facts', 'key_order', 'entity_id, id') IS NOT NULL AS ko_set;
SELECT sift.table_set_option('facts', 'skip_index', 'entity_id: bloom') IS NOT NULL AS skip_set;
SELECT sift.create_projection('facts', 'by_ent_dim',
	'GROUP BY entity_id, dim_id MEASURES count(*), sum(metric_a), min(metric_a), max(metric_a), sum(metric_b)') IS NOT NULL AS proj_created;

SELECT (sift._test_f2_compact_stats(true)).calls >= 0 AS reset_compact;

-- 9 ascending waves of INSERT across disjoint even entity_id ranges (leaving odd entity_ids absent
-- inside [min, max] for bloom skip-index verification) + edge groups with NULL dim_id, NULL metric_a,
-- INT64_MAX (9223372036854775807), and INT64_MIN (-9223372036854775808) in single-value groups so sum stays exact.
DO $$
DECLARE w int;
BEGIN
	FOR w IN 0 .. 8 LOOP
		INSERT INTO facts
		SELECT
			w * 2048 + g,
			(w * 20 + 1 + (g % 20)) * 2,
			CASE WHEN g % 17 = 0 THEN NULL ELSE 1 + (g % 6) END,
			CASE WHEN g % 19 = 0 THEN NULL ELSE ((w * 2048 + g) * 13) % 1000 END,
			(g * 7) % 500
		FROM generate_series(1, 2048) g;
		COMMIT;
	END LOOP;
END $$;

INSERT INTO facts VALUES
	(90001, 400, 1, 9223372036854775807, 10),
	(90002, 400, 1, NULL, 20),
	(90003, 402, 2, -9223372036854775808, 30),
	(90004, 402, NULL, NULL, 40),
	(90005, 404, NULL, 0, 50),
	(90006, 404, NULL, 42, 60);

SELECT sift.promote('facts') >= 0 AS promoted_waves;
SELECT sum(bytes) AS ingested_bytes FROM sift.parts('facts') WHERE kind = 'immutable' \gset

VACUUM (FREEZE, ANALYZE) facts;
SELECT (sift.table_maintain('facts')).busy = false AS maintained_1;
SELECT sift.merge('facts', true) >= 0 AS merged_1;

SELECT calls >= 1 AS did_compact,
       bytes_out > 0 AS wrote_bytes,
       round((:ingested_bytes + bytes_out)::numeric / :ingested_bytes, 2) <= 3.5 AS wa_within_3_5x
FROM sift._test_f2_compact_stats(false);

-- Confirm bloom skip_index still prunes absent odd entity_id inside [min, max] after compaction.
-- Querying id (unprojected) scans base granules so the bloom skip index on entity_id is exercised.
SELECT pg_temp.skip_pruned('SELECT count(*), sum(id) FROM facts WHERE entity_id = 111') > 0 AS skip_index_pruned;

-- Planner check under DEFAULT settings with max_parallel_workers_per_gather = 0.
SET max_parallel_workers_per_gather = 0;
SELECT proj = 'by_ent_dim' AS ser_proj_picked,
       NOT has_gather AS ser_no_gather,
       proj_parts > 0 AS ser_proj_used,
       base_parts = 0 AS ser_zero_base_parts
FROM pg_temp.proj_plan_check(
	'SELECT entity_id, dim_id, count(*), sum(metric_a), min(metric_a), max(metric_a), sum(metric_b) FROM facts GROUP BY entity_id, dim_id'
);

-- Planner check under DEFAULT settings with max_parallel_workers_per_gather = 2 and parallel_setup_cost = 0:
-- projection stays cleanly single-process (no redundant Gather over projection).
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT proj = 'by_ent_dim' AS par_proj_picked,
       NOT has_gather AS par_no_gather,
       proj_parts > 0 AS par_proj_used,
       base_parts = 0 AS par_zero_base_parts
FROM pg_temp.proj_plan_check(
	'SELECT entity_id, dim_id, count(*), sum(metric_a), min(metric_a), max(metric_a), sum(metric_b) FROM facts GROUP BY entity_id, dim_id'
);

-- Exact EXCEPT ALL parity vs PG SeqScan on NULL keys, NULL measures, and INT64_MAX / INT64_MIN (with parallel enabled).
SELECT
	pg_temp.parity_diff('SELECT entity_id, dim_id, count(*) AS c, sum(metric_a) AS sa, min(metric_a) AS mna, max(metric_a) AS mxa, sum(metric_b) AS sb FROM facts GROUP BY entity_id, dim_id') = 0 AS clean_full_gb_parity,
	pg_temp.parity_diff('SELECT entity_id, count(*) AS c, min(metric_a) AS mna, max(metric_a) AS mxa, sum(metric_b) AS sb FROM facts WHERE dim_id IS NULL GROUP BY entity_id') = 0 AS clean_null_key_parity,
	pg_temp.parity_diff('SELECT entity_id, dim_id, count(*) AS c, min(metric_a) AS mna, max(metric_a) AS mxa FROM facts WHERE entity_id IN (400, 402, 404) GROUP BY entity_id, dim_id') = 0 AS clean_int64_extrema_parity;

-- Narrow col_delta UPDATE + DELETE (live dirty state) parity.
UPDATE facts SET metric_b = metric_b + 5 WHERE id BETWEEN 1 AND 200;
UPDATE facts SET metric_a = metric_a + 1 WHERE id BETWEEN 201 AND 300 AND metric_a IS NOT NULL;
DELETE FROM facts WHERE id BETWEEN 301 AND 500;

SELECT
	pg_temp.parity_diff('SELECT entity_id, dim_id, count(*) AS c, sum(metric_a) AS sa, min(metric_a) AS mna, max(metric_a) AS mxa, sum(metric_b) AS sb FROM facts GROUP BY entity_id, dim_id') = 0 AS dirty_full_gb_parity,
	pg_temp.parity_diff('SELECT entity_id, count(*) AS c, min(metric_a) AS mna, max(metric_a) AS mxa, sum(metric_b) AS sb FROM facts WHERE dim_id IS NULL GROUP BY entity_id') = 0 AS dirty_null_key_parity,
	pg_temp.parity_diff('SELECT entity_id, dim_id, count(*) AS c, min(metric_a) AS mna, max(metric_a) AS mxa FROM facts WHERE entity_id IN (400, 402, 404) GROUP BY entity_id, dim_id') = 0 AS dirty_int64_extrema_parity;

-- Post-compaction (VACUUM + sift.merge) parity, projection re-selection, and sift.check('facts', true) = 0.
VACUUM (FREEZE, ANALYZE) facts;
SELECT sift.merge('facts', true) >= 0 AS merged_after_dml;

SELECT proj = 'by_ent_dim' AS post_merge_proj_picked,
       NOT has_gather AS post_merge_no_gather,
       proj_parts > 0 AS post_merge_proj_used,
       base_parts = 0 AS post_merge_zero_base_parts
FROM pg_temp.proj_plan_check(
	'SELECT entity_id, dim_id, count(*), sum(metric_a), min(metric_a), max(metric_a), sum(metric_b) FROM facts GROUP BY entity_id, dim_id'
);

SELECT
	pg_temp.parity_diff('SELECT entity_id, dim_id, count(*) AS c, sum(metric_a) AS sa, min(metric_a) AS mna, max(metric_a) AS mxa, sum(metric_b) AS sb FROM facts GROUP BY entity_id, dim_id') = 0 AS post_merge_gb_parity,
	pg_temp.parity_diff('SELECT entity_id, count(*) AS c, min(metric_a) AS mna, max(metric_a) AS mxa, sum(metric_b) AS sb FROM facts WHERE dim_id IS NULL GROUP BY entity_id') = 0 AS post_merge_null_key_parity,
	pg_temp.parity_diff('SELECT entity_id, dim_id, count(*) AS c, min(metric_a) AS mna, max(metric_a) AS mxa FROM facts WHERE entity_id IN (400, 402, 404) GROUP BY entity_id, dim_id') = 0 AS post_merge_int64_extrema_parity;

SELECT count(*) = 0 AS check_clean FROM sift.check('facts', true);

DROP TABLE facts;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET sift.test_limits;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET client_min_messages;
RESET jit;
DROP EXTENSION pg_sift_test, pg_sift;
