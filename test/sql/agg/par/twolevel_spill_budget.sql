-- High-cardinality two-level (256-bucket) spillable hash aggregation under tight work_mem
-- with parallel workers: verifies exact heap parity, Sift Aggregate execution (0 PG Sort/Tuplesort),
-- bounded memory under tight work_mem across multiple workers, and zero leftover temp files.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts (
	entity_id int NOT NULL,
	dim_id int NOT NULL,
	metric_a bigint NOT NULL,
	metric_b float8
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
	CASE WHEN i % 5 = 0 THEN i % 100 ELSE i END AS entity_id,
	i % 64 AS dim_id,
	(i % 1000)::bigint AS metric_a,
	CASE WHEN i % 11 = 0 THEN NULL ELSE (i % 500) * 0.25 END AS metric_b
-- crosses the ~100K group two-level hash conversion threshold and forces spill under tight work_mem
FROM generate_series(1, 120000) AS i;

CREATE INDEX facts_col ON facts USING sift_col (entity_id, dim_id, metric_a, metric_b);
VACUUM (FREEZE, ANALYZE) facts;

CREATE FUNCTION check_par_spill(q text)
RETURNS TABLE (sift_rows bigint, differ bigint, has_sift_agg bool, has_pg_sort bool)
LANGUAGE plpgsql AS $$
DECLARE
	plan_txt text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	has_sift_agg := false;
	has_pg_sort := false;
	FOR plan_txt IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF position('Sift Aggregate' in plan_txt) > 0 THEN
			has_sift_agg := true;
		END IF;
		IF position('Sort' in plan_txt) > 0 THEN
			has_pg_sort := true;
		END IF;
	END LOOP;

	EXECUTE 'CREATE TEMP TABLE _sift_res AS ' || q;
	SELECT count(*) INTO sift_rows FROM _sift_res;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _heap_res AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);

	SELECT count(*) INTO differ FROM (
		(SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _heap_res)
		UNION ALL
		(SELECT * FROM _heap_res EXCEPT ALL SELECT * FROM _sift_res)
	) d;
	DROP TABLE _sift_res, _heap_res;
	RETURN NEXT;
END $$;

SET work_mem = '512kB';
SET hash_mem_multiplier = 1;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET parallel_leader_participation = off;

-- Parallel 2 workers under 512kB query-global shared budget (~256kB/worker)
SET max_parallel_workers_per_gather = 2;
SELECT * FROM check_par_spill(
	'SELECT entity_id, count(*) AS c, sum(metric_a) AS sa, sum(metric_b) AS sb FROM facts GROUP BY entity_id'
);

-- Parallel 4 workers under 512kB query-global shared budget (~128kB/worker)
SET max_parallel_workers_per_gather = 4;
SELECT * FROM check_par_spill(
	'SELECT entity_id, dim_id, count(*) AS c, sum(metric_a) AS sa FROM facts GROUP BY entity_id, dim_id'
);

-- Serial two-level spill under tight 256kB work_mem (hot entities + 96K cold entities)
SET max_parallel_workers_per_gather = 0;
SET work_mem = '256kB';
SELECT * FROM check_par_spill(
	'SELECT entity_id, count(*) AS c, sum(metric_a) AS sa, avg(metric_b) AS ab FROM facts GROUP BY entity_id'
);

-- Serial two-level SiftTwoLevelHT (256-bucket conversion + cold bucket eviction) under 4MB work_mem
SET sift.agg_force = on;
SET work_mem = '4MB';
SELECT * FROM check_par_spill(
	'SELECT entity_id, count(*) AS c FROM facts GROUP BY entity_id'
);

-- Serial two-level SiftTwoLevelHT multi-agg cold eviction under 6MB work_mem
SET work_mem = '6MB';
SELECT * FROM check_par_spill(
	'SELECT entity_id, count(*) AS c, sum(metric_a) AS sa, avg(metric_b) AS ab FROM facts GROUP BY entity_id'
);
RESET sift.agg_force;

-- EXPLAIN (ANALYZE, VERBOSE, BUFFERS, FORMAT JSON) execution mechanics:
-- verify bounded spill/temp usage under work_mem = '512kB' across workers = 2 vs 0,
-- and confirm two-level hash agg fired (parallel Hash Partitions > 0; serial Two-level hash table).
CREATE FUNCTION check_twolevel_json(q text, expect_par bool, expect_twolevel_ht bool)
RETURNS TABLE (
	has_sift_agg bool,
	has_pg_sort bool,
	twolevel_fired bool,
	workers_ok bool,
	spill_bounded bool
)
LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
	sift_node jsonb;
	grp_mode text;
	par_parts bigint;
	peak_b bigint;
	budget_b bigint;
	spills bigint;
	tmp_wr bigint;
	w_launched int;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, BUFFERS, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;

	WITH RECURSIVE nodes(n) AS (
		SELECT plan->0->'Plan'
		UNION ALL
		SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
	)
	SELECT
		bool_or(n->>'Custom Plan Provider' = 'Sift Aggregate'),
		bool_or(n->>'Node Type' IN ('Sort', 'Incremental Sort')),
		max(COALESCE((n->>'Temp Written Blocks')::bigint, 0)),
		max(COALESCE((n->>'Workers Launched')::int, 0))
	INTO has_sift_agg, has_pg_sort, tmp_wr, w_launched
	FROM nodes;

	WITH RECURSIVE nodes(n) AS (
		SELECT plan->0->'Plan'
		UNION ALL
		SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
	)
	SELECT n INTO sift_node
	FROM nodes
	WHERE n->>'Custom Plan Provider' = 'Sift Aggregate'
	LIMIT 1;

	grp_mode := sift_node->'Sift'->'Execution'->>'Grouping Method';
	par_parts := COALESCE((sift_node->'Sift'->'Parallel Work'->>'Hash Partitions')::bigint, 0);
	peak_b := COALESCE((sift_node->'Sift'->'I/O and Memory'->>'Peak Memory')::bigint, 0);
	budget_b := COALESCE((sift_node->'Sift'->'I/O and Memory'->>'Memory Budget')::bigint, 0);
	spills := COALESCE((sift_node->'Sift'->'I/O and Memory'->>'Spill Count')::bigint, 0);

	IF expect_par THEN
		workers_ok := w_launched >= 1;
		twolevel_fired := par_parts >= 16;
		spill_bounded := tmp_wr > 0 AND tmp_wr < 10000;
	ELSIF expect_twolevel_ht THEN
		workers_ok := w_launched = 0;
		twolevel_fired := grp_mode = 'Two-level hash table';
		spill_bounded := spills > 0 AND budget_b > 0 AND peak_b <= budget_b * 2 AND tmp_wr > 0 AND tmp_wr < 10000;
	ELSE
		workers_ok := w_launched = 0;
		twolevel_fired := spills > 0;
		spill_bounded := spills > 0 AND budget_b > 0 AND peak_b <= budget_b AND tmp_wr > 0 AND tmp_wr < 5000;
	END IF;
	RETURN NEXT;
END $$;

SET work_mem = '512kB';
SET max_parallel_workers_per_gather = 2;
SELECT 'par2_512k' AS case_name, * FROM check_twolevel_json(
	'SELECT entity_id, count(*) AS c, sum(metric_a) AS sa FROM facts GROUP BY entity_id',
	true, false
);

SET max_parallel_workers_per_gather = 0;
SELECT 'serial_512k' AS case_name, * FROM check_twolevel_json(
	'SELECT entity_id, count(*) AS c, sum(metric_a) AS sa FROM facts GROUP BY entity_id',
	false, false
);

SET sift.agg_force = on;
SET work_mem = '4MB';
SELECT 'serial_4mb_twolevel_ht' AS case_name, * FROM check_twolevel_json(
	'SELECT entity_id, dim_id, count(*) AS c FROM facts GROUP BY entity_id, dim_id',
	false, true
);
RESET sift.agg_force;

-- Verify zero leftover temp files after sift_col spill cleanup
SELECT count(*) = 0 AS no_temp_files FROM pg_ls_tmpdir();

-- Format 2.1 sift_table pass: parallel (Workers Launched >= 1, Hash Partitions >= 16)
-- and serial Two-level hash table spill under tight work_mem, verified against PG SeqScan on heap facts.
CREATE TABLE facts_tbl (
	entity_id int NOT NULL,
	dim_id int NOT NULL,
	metric_a bigint NOT NULL,
	metric_b float8
) USING sift_table;

INSERT INTO facts_tbl SELECT entity_id, dim_id, metric_a, metric_b FROM facts;
VACUUM ANALYZE facts_tbl;

CREATE FUNCTION check_tbl_parity(q_tbl text, q_heap text)
RETURNS TABLE (sift_rows bigint, differ bigint, has_sift_agg bool, has_pg_sort bool)
LANGUAGE plpgsql AS $$
DECLARE
	plan_txt text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	has_sift_agg := false;
	has_pg_sort := false;
	FOR plan_txt IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q_tbl LOOP
		IF position('Sift Aggregate' in plan_txt) > 0 THEN
			has_sift_agg := true;
		END IF;
		IF position('Sort' in plan_txt) > 0 THEN
			has_pg_sort := true;
		END IF;
	END LOOP;

	EXECUTE 'CREATE TEMP TABLE _sift_res AS ' || q_tbl;
	SELECT count(*) INTO sift_rows FROM _sift_res;
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_indexonlyscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _heap_res AS ' || q_heap;
	PERFORM set_config('enable_indexscan', 'on', true);
	PERFORM set_config('enable_indexonlyscan', 'on', true);
	PERFORM set_config('enable_bitmapscan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);

	SELECT count(*) INTO differ FROM (
		(SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _heap_res)
		UNION ALL
		(SELECT * FROM _heap_res EXCEPT ALL SELECT * FROM _sift_res)
	) d;
	DROP TABLE _sift_res, _heap_res;
	RETURN NEXT;
END $$;

SET work_mem = '512kB';
SET hash_mem_multiplier = 1;
SET max_parallel_workers_per_gather = 2;
SELECT 'tbl_par2_parity' AS case_name, * FROM check_tbl_parity(
	'SELECT entity_id, count(*) AS c, sum(metric_a) AS sa, sum(metric_b) AS sb FROM facts_tbl GROUP BY entity_id',
	'SELECT entity_id, count(*) AS c, sum(metric_a) AS sa, sum(metric_b) AS sb FROM facts GROUP BY entity_id'
);
SELECT 'tbl_par2_512k' AS case_name, * FROM check_twolevel_json(
	'SELECT entity_id, count(*) AS c, sum(metric_a) AS sa FROM facts_tbl GROUP BY entity_id',
	true, false
);

SET max_parallel_workers_per_gather = 0;
SELECT 'tbl_serial_512k' AS case_name, * FROM check_twolevel_json(
	'SELECT entity_id, count(*) AS c, sum(metric_a) AS sa FROM facts_tbl GROUP BY entity_id',
	false, false
);

SET sift.agg_force = on;
SET work_mem = '4MB';
SELECT 'tbl_serial_4mb_parity' AS case_name, * FROM check_tbl_parity(
	'SELECT entity_id, dim_id, count(*) AS c FROM facts_tbl GROUP BY entity_id, dim_id',
	'SELECT entity_id, dim_id, count(*) AS c FROM facts GROUP BY entity_id, dim_id'
);
SELECT 'tbl_serial_4mb_twolevel_ht' AS case_name, * FROM check_twolevel_json(
	'SELECT entity_id, dim_id, count(*) AS c FROM facts_tbl GROUP BY entity_id, dim_id',
	false, true
);
RESET sift.agg_force;

-- 2-point N (30,000 groups) vs 4N (120,000 groups) scale law under fixed work_mem = '512kB':
-- verify O(1)/sub-linear internal Peak Memory and true OS high-water RSS delta across the 4x group jump.
CREATE TABLE facts_scale_n (entity_id int NOT NULL, metric_a bigint NOT NULL) USING sift_table;
INSERT INTO facts_scale_n SELECT i, (i % 1000)::bigint FROM generate_series(1, 30000) AS i;
VACUUM ANALYZE facts_scale_n;

CREATE TABLE facts_scale_4n (entity_id int NOT NULL, metric_a bigint NOT NULL) USING sift_table;
-- 4x scale point requires 120,000 distinct groups to prove O(1) spill peak memory and RSS over N=30,000
INSERT INTO facts_scale_4n SELECT i, (i % 1000)::bigint FROM generate_series(1, 120000) AS i;
VACUUM ANALYZE facts_scale_4n;

CREATE FUNCTION measure_scale_point(q text)
RETURNS TABLE (groups_out bigint, peak_b bigint, budget_b bigint, spills bigint, rss_delta_kb bigint)
LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
	sift_node jsonb;
	rss_start bigint;
	rss_peak bigint;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	rss_start := sift._test_rss_peak_start();
	EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, BUFFERS, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	rss_peak := sift._test_rss_peak_stop();
	rss_delta_kb := GREATEST(rss_peak - rss_start, 0);

	WITH RECURSIVE nodes(n) AS (
		SELECT plan->0->'Plan'
		UNION ALL
		SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
	)
	SELECT n INTO sift_node
	FROM nodes
	WHERE n->>'Custom Plan Provider' = 'Sift Aggregate'
	LIMIT 1;

	groups_out := COALESCE((sift_node->>'Actual Rows')::numeric::bigint, 0);
	peak_b := COALESCE((sift_node->'Sift'->'I/O and Memory'->>'Peak Memory')::bigint, 0);
	budget_b := COALESCE((sift_node->'Sift'->'I/O and Memory'->>'Memory Budget')::bigint, 0);
	spills := COALESCE((sift_node->'Sift'->'I/O and Memory'->>'Spill Count')::bigint, 0);
	RETURN NEXT;
END $$;

SET max_parallel_workers_per_gather = 0;
SET work_mem = '512kB';
SET hash_mem_multiplier = 1;
-- Warm allocator/cache arenas before measuring 2-point RSS growth
SELECT count(*) = 30000 AS scale_warm_ok FROM (SELECT entity_id, sum(metric_a) FROM facts_scale_n GROUP BY entity_id) w;

WITH
	p_n AS (SELECT * FROM measure_scale_point('SELECT entity_id, count(*) AS c, sum(metric_a) AS sa FROM facts_scale_n GROUP BY entity_id')),
	p_4n AS (SELECT * FROM measure_scale_point('SELECT entity_id, count(*) AS c, sum(metric_a) AS sa FROM facts_scale_4n GROUP BY entity_id')),
	dbg AS (SELECT current_setting('debug_assertions') = 'on' AS is_cassert)
SELECT
	p_n.groups_out = 30000 AND p_4n.groups_out = 120000 AS exact_4x_groups,
	p_n.spills > 0 AND p_4n.spills > 0 AS both_spilled,
	p_n.peak_b > 0 AND p_n.peak_b <= p_n.budget_b AND p_4n.peak_b > 0 AND p_4n.peak_b <= p_4n.budget_b AS within_budget,
	p_4n.peak_b <= p_n.peak_b * 2 AS peak_o1_bounded,
	(dbg.is_cassert OR (p_4n.rss_delta_kb <= GREATEST(p_n.rss_delta_kb * 2, 16384) AND p_4n.rss_delta_kb < 32768)) AS rss_o1_bounded
FROM p_n, p_4n, dbg;

-- Verify zero leftover temp files after sift_table + 2-point scale spill cleanup
SELECT count(*) = 0 AS no_temp_files_after_tbl FROM pg_ls_tmpdir();

DROP FUNCTION measure_scale_point(text);
DROP FUNCTION check_tbl_parity(text, text);
DROP FUNCTION check_twolevel_json(text, bool, bool);
DROP FUNCTION check_par_spill(text);
DROP TABLE facts_scale_4n, facts_scale_n, facts_tbl, facts;
DROP EXTENSION pg_sift_test;
