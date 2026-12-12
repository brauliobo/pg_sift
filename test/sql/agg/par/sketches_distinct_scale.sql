-- Parallel COUNT(DISTINCT), percentile_cont / percentile_disc, and vectorized HLL
-- (sift.approx_count_distinct) scaling & parity vs heap across Format 2.0 and Format 2.1.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts_20 (
	entity_id int NOT NULL,
	dim_id int NOT NULL,
	tag text,
	metric_i int,
	metric_f float8
) WITH (autovacuum_enabled = false);

INSERT INTO facts_20
SELECT
	(i * 37) % 12000 AS entity_id,
	i % 16 AS dim_id,
	CASE WHEN i % 13 = 0 THEN NULL ELSE 't_' || ((i * 19) % 4000)::text END AS tag,
	CASE WHEN i % 9 = 0 THEN NULL ELSE (i * 7) % 500 END AS metric_i,
	CASE WHEN i % 11 = 0 THEN NULL ELSE ((i * 13) % 1000) * 0.125 END AS metric_f
FROM generate_series(1, 32000) AS i;

CREATE INDEX facts_20_col ON facts_20 USING sift_col (entity_id, dim_id, tag, metric_i, metric_f);
VACUUM (FREEZE, ANALYZE) facts_20;

-- Format 2.1 table with identical data
CREATE TABLE facts_21 (LIKE facts_20) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO facts_21 SELECT * FROM facts_20;
VACUUM (FREEZE, ANALYZE) facts_21;

CREATE FUNCTION cmp_exact(q text)
RETURNS TABLE (rows bigint, differ bigint)
LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'CREATE TEMP TABLE _s AS ' || q;
	SELECT count(*) INTO rows FROM _s;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _h AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);
	SELECT count(*) INTO differ FROM (
		(SELECT * FROM _s EXCEPT ALL SELECT * FROM _h)
		UNION ALL
		(SELECT * FROM _h EXCEPT ALL SELECT * FROM _s)
	) d;
	DROP TABLE _s, _h;
	RETURN NEXT;
END $$;

SET work_mem = '256kB';
SET hash_mem_multiplier = 1;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET parallel_leader_participation = off;
SET max_parallel_workers_per_gather = 2;

-- Parallel exact COUNT(DISTINCT) with spill on int and text (Format 2.0 + 2.1)
SELECT 'f20_dist' AS label, * FROM cmp_exact(
	'SELECT dim_id, count(DISTINCT entity_id) AS de, count(DISTINCT tag) AS dt FROM facts_20 GROUP BY dim_id'
)
UNION ALL
SELECT 'f21_dist', * FROM cmp_exact(
	'SELECT dim_id, count(DISTINCT entity_id) AS de, count(DISTINCT tag) AS dt FROM facts_21 GROUP BY dim_id'
)
UNION ALL
-- Single-pass raw columnar percentile_cont (ASC & DESC) and percentile_disc (float8, int4, text)
SELECT 'f20_pct', * FROM cmp_exact(
	'SELECT dim_id,
		percentile_cont(0.5) WITHIN GROUP (ORDER BY metric_f) AS p50,
		percentile_cont(0.9) WITHIN GROUP (ORDER BY metric_f DESC) AS p90d,
		percentile_disc(0.5) WITHIN GROUP (ORDER BY metric_f) AS d50f,
		percentile_disc(0.75) WITHIN GROUP (ORDER BY metric_i) AS d75i,
		percentile_disc(0.5) WITHIN GROUP (ORDER BY tag) AS d50t
	 FROM facts_20 GROUP BY dim_id'
)
UNION ALL
SELECT 'f21_pct', * FROM cmp_exact(
	'SELECT dim_id,
		percentile_cont(0.5) WITHIN GROUP (ORDER BY metric_f) AS p50,
		percentile_cont(0.9) WITHIN GROUP (ORDER BY metric_f DESC) AS p90d,
		percentile_disc(0.5) WITHIN GROUP (ORDER BY metric_f) AS d50f,
		percentile_disc(0.75) WITHIN GROUP (ORDER BY metric_i) AS d75i,
		percentile_disc(0.5) WITHIN GROUP (ORDER BY tag) AS d50t
	 FROM facts_21 GROUP BY dim_id'
)
UNION ALL
-- Vectorized HLL sift.approx_count_distinct: exact deterministic parity between Sift and PG heap
SELECT 'f20_hll_plain', * FROM cmp_exact(
	'SELECT sift.approx_count_distinct(entity_id) AS ae, sift.approx_count_distinct(tag) AS at FROM facts_20'
)
UNION ALL
SELECT 'f20_hll_grp', * FROM cmp_exact(
	'SELECT dim_id, sift.approx_count_distinct(entity_id) AS ae, sift.approx_count_distinct(tag) AS at FROM facts_20 GROUP BY dim_id'
)
UNION ALL
SELECT 'f21_hll_grp', * FROM cmp_exact(
	'SELECT dim_id, sift.approx_count_distinct(entity_id) AS ae, sift.approx_count_distinct(tag) AS at FROM facts_21 GROUP BY dim_id'
);

-- Verify HLL relative accuracy (< 3% error vs exact COUNT(DISTINCT))
SELECT
	abs(sift.approx_count_distinct(entity_id) - count(DISTINCT entity_id))::float8 / count(DISTINCT entity_id) < 0.03 AS entity_hll_accurate,
	abs(sift.approx_count_distinct(tag) - count(DISTINCT tag))::float8 / count(DISTINCT tag) < 0.03 AS tag_hll_accurate
FROM facts_20;

-- EXPLAIN (ANALYZE, VERBOSE, FORMAT JSON) execution mechanics + 2-point scaling:
-- prove vectorized HLL, T-Digest bracketed quantile (>= 4096 rows/group), and columnar block sort
-- execute inside Sift Aggregate with 0 PG Sort / Tuplesort / PG Aggregate fallbacks.
CREATE FUNCTION check_exec_mech(q text)
RETURNS TABLE (
	has_sift_agg bool,
	has_pg_sort bool,
	has_pg_agg bool,
	groups_sorted bigint,
	actual_rows bigint,
	aggs_pushed bool,
	peak_mem_bytes bigint,
	budget_bytes bigint
)
LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;

	WITH RECURSIVE nodes(n) AS (
		SELECT plan->0->'Plan'
		UNION ALL
		SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
	)
	SELECT
		bool_or(n->>'Custom Plan Provider' = 'Sift Aggregate'),
		bool_or(n->>'Node Type' IN ('Sort', 'Incremental Sort')),
		bool_or(n->>'Node Type' IN ('Aggregate', 'HashAggregate', 'GroupAggregate')),
		max(COALESCE((n->>'Groups Sorted')::bigint, 0)),
		(plan->0->'Plan'->>'Actual Rows')::numeric::bigint,
		bool_or(jsonb_array_length(COALESCE(n->'Aggregates', '[]'::jsonb)) > 0),
		max(COALESCE((n->'Sift'->'I/O and Memory'->>'Peak Memory')::bigint, 0)),
		max(COALESCE((n->'Sift'->'I/O and Memory'->>'Memory Budget')::bigint, 0))
	INTO has_sift_agg, has_pg_sort, has_pg_agg, groups_sorted, actual_rows, aggs_pushed, peak_mem_bytes, budget_bytes
	FROM nodes;
	RETURN NEXT;
END $$;

SET max_parallel_workers_per_gather = 0;
SET work_mem = '4MB';
SET sift.agg_force = on;

-- Vectorized HLL execution plan check (Format 2.0 & 2.1)
SELECT 'hll_f20_mech' AS label, has_sift_agg, has_pg_sort, has_pg_agg, groups_sorted, actual_rows, aggs_pushed FROM check_exec_mech(
	'SELECT dim_id, sift.approx_count_distinct(entity_id) AS ae, sift.approx_count_distinct(tag) AS at FROM facts_20 GROUP BY dim_id'
)
UNION ALL
SELECT 'hll_f21_mech', has_sift_agg, has_pg_sort, has_pg_agg, groups_sorted, actual_rows, aggs_pushed FROM check_exec_mech(
	'SELECT dim_id, sift.approx_count_distinct(entity_id) AS ae, sift.approx_count_distinct(tag) AS at FROM facts_21 GROUP BY dim_id'
)
UNION ALL
-- Large-group (> 4096 rows/group) T-Digest bracketed percentile_cont + percentile_disc
SELECT 'tdigest_f20_mech', has_sift_agg, has_pg_sort, has_pg_agg, groups_sorted, actual_rows, aggs_pushed FROM check_exec_mech(
	'SELECT dim_id % 4 AS b, percentile_cont(0.5) WITHIN GROUP (ORDER BY metric_f) AS p50, percentile_cont(0.95) WITHIN GROUP (ORDER BY metric_f) AS p95 FROM facts_20 GROUP BY dim_id % 4'
)
UNION ALL
-- Columnar block sort (ORDER BY on Sift Aggregate: Groups Sorted > 0, 0 PG Sort nodes)
SELECT 'bsort_f20_mech', has_sift_agg, has_pg_sort, has_pg_agg, groups_sorted, actual_rows, aggs_pushed FROM check_exec_mech(
	'SELECT dim_id, count(*) AS c, sum(metric_i) AS s FROM facts_20 GROUP BY dim_id ORDER BY dim_id DESC'
)
UNION ALL
SELECT 'bsort_f21_mech', has_sift_agg, has_pg_sort, has_pg_agg, groups_sorted, actual_rows, aggs_pushed FROM check_exec_mech(
	'SELECT dim_id, count(*) AS c, sum(metric_i) AS s FROM facts_21 GROUP BY dim_id ORDER BY dim_id DESC'
);
RESET sift.agg_force;

-- Exact parity on the > 4096 rows/group T-Digest bracketed percentile query
SELECT 'tdigest_large_grp_parity' AS label, * FROM cmp_exact(
	'SELECT dim_id % 4 AS b, percentile_cont(0.5) WITHIN GROUP (ORDER BY metric_f) AS p50, percentile_cont(0.95) WITHIN GROUP (ORDER BY metric_f) AS p95, percentile_disc(0.9) WITHIN GROUP (ORDER BY metric_f DESC) AS d90 FROM facts_20 GROUP BY dim_id % 4'
);

-- True 2-point group-cardinality scaling check (N = 2000 vs 4N = 8000 groups under fixed tight work_mem):
-- both stay vectorized in Sift Aggregate with 0 PG Sort/Aggregate, bounded Peak Memory, and exact heap parity.
SET work_mem = '512kB';
SET sift.agg_force = on;
WITH s1 AS (
	SELECT * FROM check_exec_mech(
		'SELECT entity_id % 2000 AS k, count(*) AS c, sum(metric_i) AS s FROM facts_20 GROUP BY entity_id % 2000 ORDER BY k'
	)
),
s2 AS (
	SELECT * FROM check_exec_mech(
		'SELECT entity_id % 8000 AS k, count(*) AS c, sum(metric_i) AS s FROM facts_20 GROUP BY entity_id % 8000 ORDER BY k'
	)
)
SELECT
	s1.has_sift_agg AND s2.has_sift_agg AS both_sift_agg,
	NOT s1.has_pg_sort AND NOT s2.has_pg_sort AS zero_pg_sort,
	NOT s1.has_pg_agg AND NOT s2.has_pg_agg AS zero_pg_agg,
	s1.actual_rows = 2000 AND s2.actual_rows = 8000 AS four_x_groups,
	s1.groups_sorted = 2000 AND s2.groups_sorted = 8000 AS bsort_four_x,
	s1.peak_mem_bytes > 0 AND s2.peak_mem_bytes > 0 AND s2.budget_bytes > 0
		AND s2.peak_mem_bytes <= greatest((s1.peak_mem_bytes * 1.5)::bigint, s2.budget_bytes * 2) AS peak_mem_bounded
FROM s1, s2;
RESET sift.agg_force;

SELECT 'scale_8000_parity' AS label, * FROM cmp_exact(
	'SELECT entity_id % 8000 AS k, count(*) AS c, sum(metric_i) AS s FROM facts_20 GROUP BY entity_id % 8000 ORDER BY k'
);

TRUNCATE facts_20;
INSERT INTO facts_20 (entity_id, dim_id, metric_i)
SELECT (i * 37) % 8192, i % 16, i % 97 FROM generate_series(0, 8191) i;
VACUUM (FREEZE, ANALYZE) facts_20;
SET work_mem = '4MB';
SET sift.agg_force = on;
SET jit = off;
DO $$
DECLARE
	n int;
	budget int;
	fan int;
	q text;
	p jsonb;
	runs int;
	depth int;
	headers int;
	payload bigint;
BEGIN
	FOR n, budget, fan, depth, headers IN VALUES
		(512, 262144, 8, 2, 16 + 2),
		(2048, 262144, 8, 2, 64 + 8),
		(8192, 262144, 8, 3, 256 + 32 + 4),
		(2048, 65536, 2, 6, 64 + 32 + 16 + 8 + 4 + 2)
	LOOP
		PERFORM set_config('sift.test_limits', 'bsort_run_rows=32,bsort_bytes=' || budget, true);
		q := format('SELECT entity_id %% %s AS k, count(*) AS c, sum(metric_i) AS s FROM facts_20 GROUP BY 1 ORDER BY k', n);
		EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, WAL, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO p;
		p := p->0->'Plan';
		runs := n / 32;
		payload := (p->>'Sort Run Bytes')::bigint;
		IF (p->>'Custom Plan Provider' = 'Sift Aggregate' AND p->'Plans' IS NULL
			AND (p->>'Groups Sorted')::int = n AND (p->>'Actual Rows')::numeric = n
			AND (p->>'Group Output Batches')::int = 0 AND (p->>'Sort Initial Runs')::int = runs
			AND (p->>'Sort Peak Headers')::int BETWEEN 1 AND fan + 1 AND (p->>'Sort Fan-in')::int = fan
			AND (p->>'Sort Budget')::int = budget AND (p->>'Sort Peak Bytes')::int BETWEEN 1 AND budget
			AND (p->>'Sort Input Buffer')::int BETWEEN 1 AND (CASE fan WHEN 8 THEN 4096 ELSE 1024 END)
			AND (p->>'Sort Run Comparisons')::bigint BETWEEN 1 AND 32 * n
			AND (p->>'Sort Merge Comparisons')::bigint BETWEEN 1 AND (CASE fan WHEN 8 THEN 9 ELSE 5 END) * n * depth
			AND (p->>'Sort Merge Rows')::bigint = n * depth AND payload > 0
			AND (p->>'Temp Written Blocks')::bigint > 0 AND (p->>'Temp Read Blocks')::bigint > 0
			AND (p->>'Sort Bytes Written')::bigint BETWEEN depth * payload AND depth * payload + 32 * headers
			AND (p->>'Sort Bytes Read')::bigint BETWEEN depth * payload AND depth * payload + 32 * headers
			AND (p->>'WAL Bytes')::bigint = 0) IS NOT TRUE THEN
			RAISE EXCEPTION 'unexpected block sort for % keys: %', n, p;
		END IF;
		EXECUTE 'CREATE TEMP TABLE actual AS ' || q;
		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_scan = off;
		SET LOCAL sift.enable_col_scan = off;
		EXECUTE 'CREATE TEMP TABLE expected AS ' || q;
		IF EXISTS ((SELECT row_number() OVER (), * FROM actual EXCEPT ALL SELECT row_number() OVER (), * FROM expected)
			UNION ALL (SELECT row_number() OVER (), * FROM expected EXCEPT ALL SELECT row_number() OVER (), * FROM actual)) THEN
			RAISE EXCEPTION 'wrong ordered groups for % keys', n;
		END IF;
		DROP TABLE actual, expected;
		SET LOCAL sift.enable_scan = on;
		SET LOCAL sift.enable_col_scan = on;
		SET LOCAL sift.enable_agg = on;
	END LOOP;
	SET LOCAL sift.test_limits = 'bsort_bytes=65536';
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO p;
	p := p->0->'Plan';
	IF ((p->>'Sort Initial Runs')::int > 1 AND (p->>'Sort Peak Bytes')::int BETWEEN 1 AND 65536) IS NOT TRUE THEN
		RAISE EXCEPTION 'block sort exceeded its budget with unrestricted run lengths: %', p;
	END IF;
END $$;
SET work_mem = '64kB';
SET sift.test_limits = 'bsort_run_rows=32';
DO $$
DECLARE
	q text := 'SELECT entity_id AS k, sum(metric_i) AS s FROM facts_20 GROUP BY 1 ORDER BY NULLIF(sum(metric_i) % 3, 0) NULLS FIRST, k';
	p jsonb;
	s refcursor;
	h refcursor;
	a record;
	b record;
	pos int;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO p;
	IF (p->0->'Plan'->>'Custom Plan Provider' = 'Sift Sort'
		AND p->0->'Plan'->>'Sort Method' = 'External block sort') IS NOT TRUE THEN
		RAISE EXCEPTION 'missing external cursor sort: %', p;
	END IF;
	OPEN s SCROLL FOR EXECUTE q;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	SET LOCAL sift.enable_col_scan = off;
	OPEN h SCROLL FOR EXECUTE q;
	FOREACH pos IN ARRAY ARRAY[1, 32, 33, 8192, -1, 4096, 2, 1] LOOP
		FETCH ABSOLUTE pos FROM s INTO a;
		FETCH ABSOLUTE pos FROM h INTO b;
		IF a IS DISTINCT FROM b OR a.k IS NULL THEN
			RAISE EXCEPTION 'cursor position %: % differs from %', pos, a, b;
		END IF;
	END LOOP;
	CLOSE s;
	CLOSE h;
END $$;
RESET sift.test_limits;
RESET sift.agg_force;

-- Verify zero leftover temp files
SELECT count(*) = 0 AS no_temp_files FROM pg_ls_tmpdir();

DROP FUNCTION check_exec_mech(text);
DROP FUNCTION cmp_exact(text);
DROP TABLE facts_20, facts_21;
