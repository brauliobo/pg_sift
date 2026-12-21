#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then
	echo '1..0 # SKIP requires Format 2'
	exit 0
fi

plan 8
node_init mup 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
statement_timeout = '30s'"
node_start mup || bail "start server"

sql mup <<'SQL' >/dev/null || bail "create fixture"
CREATE EXTENSION pg_sift;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;

CREATE TABLE dim_regions (
	region_code text PRIMARY KEY,
	region_group text NOT NULL
);
INSERT INTO dim_regions VALUES ('r0', 'north'), ('r1', 'south'), ('r2', 'east');

CREATE TABLE dim_entities (
	entity_id int PRIMARY KEY,
	region_code text NOT NULL,
	tier int NOT NULL
);
INSERT INTO dim_entities
SELECT i, 'r' || (i % 3), i % 4
FROM generate_series(1, 240) i;

CREATE TABLE dim_pairs (
	entity_id int NOT NULL,
	cohort_id int NOT NULL
);
INSERT INTO dim_pairs SELECT i, 1 FROM generate_series(1, 60) i;
INSERT INTO dim_pairs SELECT 61 + 3 * (i - 1), 2 FROM generate_series(1, 60) i;

CREATE TABLE dim_lookup (
	g1 int NOT NULL,
	metric_key text NOT NULL,
	group_label text NOT NULL,
	sub_label text,
	PRIMARY KEY (g1, metric_key)
);
-- Intentionally leave 'k_unmatched' absent from dim_lookup to test unmatched LEFT JOIN rows
INSERT INTO dim_lookup VALUES
	(0, 'm_a', 'grp_alpha', 'sub_1'),
	(0, 'm_b', 'grp_alpha', 'sub_2'),
	(1, 'm_a', 'grp_beta', 'sub_1'),
	(1, 'm_b', 'grp_beta', '');

CREATE TABLE facts (
	row_id int PRIMARY KEY,
	entity_id int NOT NULL,
	obs_day date NOT NULL,
	g1 int NOT NULL,
	metrics jsonb NOT NULL,
	archived_at timestamp
);

-- 32,768 rows spanning 2024-01-01..2024-06-28 across 240 entities (multiple granules)
INSERT INTO facts
SELECT i,
       1 + (i % 240),
       DATE '2024-01-01' + ((i / 180) % 180),
       i % 2,
       jsonb_build_object(
           'm_a', ((i * 7) % 17)::float8,
           'm_b', ((i * 11) % 13)::float8,
           'k_unmatched', ((i * 5) % 19)::float8
       ),
       CASE WHEN i % 41 = 0 THEN TIMESTAMP '2025-01-01 00:00:00' END
FROM generate_series(0, 32767) i;

CREATE INDEX facts_col ON facts USING sift_col (row_id, entity_id, obs_day, g1, metrics, archived_at)
WITH (key_order = 'obs_day, entity_id', paths = 'metrics.* float8', preagg = 'off', track_changes = 'row_id');

CREATE INDEX facts_map_preagg_day ON facts USING sift_preagg (entity_id, obs_day, g1)
WITH (base = 'facts_col', unnest = 'metrics.*',
      measures = 'avg(value), count(distinct row_id), count(distinct entity_id), buckets(value, 4, 12), per_fact',
      granularity = 'granule')
WHERE archived_at IS NULL;

CREATE INDEX facts_map_preagg_month ON facts USING sift_preagg (entity_id, date_trunc('month', obs_day::timestamp), g1)
WITH (base = 'facts_col', unnest = 'metrics.*',
      measures = 'avg(value), count(distinct row_id), count(distinct entity_id), buckets(value, 4, 12), per_fact',
      granularity = 'granule')
WHERE archived_at IS NULL;

VACUUM (FREEZE, ANALYZE) dim_regions, dim_entities, dim_pairs, dim_lookup, facts;

CREATE FUNCTION public.check_parity(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
	diff_cnt int;
BEGIN
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_scan = on;
	SET LOCAL sift.enable_col_scan = on;
	EXECUTE 'CREATE TEMP TABLE _sift_res ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	SET LOCAL sift.enable_col_scan = off;
	EXECUTE 'CREATE TEMP TABLE _heap_res ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO diff_cnt FROM (
		(TABLE _sift_res EXCEPT ALL TABLE _heap_res)
		UNION ALL
		(TABLE _heap_res EXCEPT ALL TABLE _sift_res)
	) d;
	DROP TABLE _sift_res, _heap_res;
	RETURN diff_cnt;
END $$;

CREATE FUNCTION public.explain_sift(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_scan = on;
	SET LOCAL sift.enable_col_scan = on;
	EXECUTE 'EXPLAIN (ANALYZE, SIFT, FORMAT JSON, TIMING OFF) ' || q INTO j;
	RETURN j;
END $$;
SQL

# 1. Ordinary map-unnest scan with dim_entities, dim_pairs, dim_lookup (unmatched LEFT JOIN), dim_regions hashed CASE SubPlan:
#    actual stored hit, positive covered granules, zero [derived_shape] refusal, exact heap parity.
out=$(sql mup <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET jit = off;
WITH q AS (
	SELECT $q$
	WITH selected_entities AS MATERIALIZED (
		SELECT e.entity_id, e.region_code
		FROM dim_entities e
		WHERE e.entity_id IN (SELECT entity_id FROM dim_pairs WHERE cohort_id = 1)
	), joined AS NOT MATERIALIZED (
		SELECT f.row_id, f.entity_id, f.g1, f.metrics,
		       CASE WHEN se.region_code IN (SELECT region_code FROM dim_regions WHERE region_group <> 'east')
		            THEN se.region_code ELSE 'other' END AS reg_bucket
		FROM facts f
		JOIN selected_entities se ON se.entity_id = f.entity_id
		WHERE f.archived_at IS NULL AND f.obs_day BETWEEN DATE '2024-02-01' AND DATE '2024-03-31'
	), expanded AS (
		SELECT j.row_id, j.entity_id, j.reg_bucket,
		       COALESCE(l.group_label, e.key) AS grp_lbl,
		       CASE WHEN l.group_label IS NOT NULL THEN nullif(l.sub_label, '') ELSE 'raw' END AS sub_lbl,
		       (e.value #>> '{}')::float8 AS v
		FROM joined j
		CROSS JOIN LATERAL jsonb_each(j.metrics) e
		LEFT JOIN dim_lookup l ON l.g1 = j.g1 AND l.metric_key = e.key
	)
	SELECT reg_bucket, grp_lbl, sub_lbl,
	       round(avg(v)::numeric, 6) AS avg_v,
	       count(DISTINCT row_id) AS n_rows,
	       count(DISTINCT entity_id) AS n_ent,
	       count(DISTINCT row_id) FILTER (WHERE v >= 12) AS hi_rows,
	       count(DISTINCT row_id) FILTER (WHERE v < 4) AS lo_rows
	FROM expanded
	GROUP BY 1, 2, 3
	$q$ AS txt
), p AS (
	SELECT public.explain_sift(txt) AS j, public.check_parity(txt) AS diff FROM q
), node AS (
	SELECT jsonb_path_query_first(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")') AS n,
	       j, diff FROM p
)
SELECT
	diff,
	n ->> 'Derived Index' IN ('facts_map_preagg_day', 'facts_map_preagg_month'),
	COALESCE((n #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0) > 0,
	COALESCE((n #>> '{Sift,Derived Coverage,Direct Granules}')::int, 0) > 0,
	NOT EXISTS (
		SELECT FROM jsonb_array_elements(COALESCE(j #> '{0,Sift Refusals}', '[]'::jsonb)) r
		WHERE r ->> 'Candidate Index' IN ('facts_map_preagg_day', 'facts_map_preagg_month')
		  AND r ->> 'Slug' = 'derived_shape'
	)
FROM node;
SQL
) || bail "ordinary map preagg check"
check "ordinary map-unnest scan hits stored preagg with positive coverage, no derived_shape refusal, and exact parity" test "$out" = '0|t|t|t|t'

# 2. Disjoint UNION ALL windows (fused unnest arms): both arms hit stored sift_preagg, exact heap parity
out=$(sql mup <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET jit = off;
WITH q AS (
	SELECT $q$
	SELECT 0 AS arm, COALESCE(l.group_label, e.key) AS grp_lbl,
	       round(avg((e.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	       count(DISTINCT f.row_id) AS n_rows,
	       count(DISTINCT f.entity_id) AS n_ent
	FROM facts f
	CROSS JOIN LATERAL jsonb_each(f.metrics) e
	LEFT JOIN dim_lookup l ON l.g1 = f.g1 AND l.metric_key = e.key
	WHERE f.archived_at IS NULL AND f.obs_day BETWEEN DATE '2024-01-01' AND DATE '2024-01-31'
	GROUP BY 1, 2
	UNION ALL
	SELECT 1 AS arm, COALESCE(l.group_label, e.key) AS grp_lbl,
	       round(avg((e.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	       count(DISTINCT f.row_id) AS n_rows,
	       count(DISTINCT f.entity_id) AS n_ent
	FROM facts f
	CROSS JOIN LATERAL jsonb_each(f.metrics) e
	LEFT JOIN dim_lookup l ON l.g1 = f.g1 AND l.metric_key = e.key
	WHERE f.archived_at IS NULL AND f.obs_day BETWEEN DATE '2024-03-01' AND DATE '2024-03-31'
	GROUP BY 1, 2
	$q$ AS txt
), p AS (
	SELECT public.explain_sift(txt) AS j, public.check_parity(txt) AS diff FROM q
), arms AS (
	SELECT n FROM p, LATERAL jsonb_path_query(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")') n
)
SELECT
	(SELECT diff FROM p),
	count(*) >= 2,
	bool_and((n ->> 'Derived Index') IN ('facts_map_preagg_day', 'facts_map_preagg_month')),
	bool_and(COALESCE((n #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0) > 0),
	bool_and(COALESCE((n #>> '{Sift,Derived Coverage,Direct Granules}')::int, 0) > 0)
FROM arms;
SQL
) || bail "disjoint UNION ALL fused arms check"
check "disjoint UNION ALL fused arms hit stored preagg on all arms with exact parity" test "$out" = '0|t|t|t|t'

# 3. Overlapping UNION ALL windows (multiplicity preservation): both arms hit stored sift_preagg, exact EXCEPT ALL parity
out=$(sql mup <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET jit = off;
WITH q AS (
	SELECT $q$
	SELECT 'w1' AS win, COALESCE(l.group_label, e.key) AS grp_lbl,
	       round(avg((e.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	       count(DISTINCT f.row_id) AS n_rows,
	       count(*) FILTER (WHERE (e.value #>> '{}')::float8 >= 12) AS hi_cnt
	FROM facts f
	CROSS JOIN LATERAL jsonb_each(f.metrics) e
	LEFT JOIN dim_lookup l ON l.g1 = f.g1 AND l.metric_key = e.key
	WHERE f.archived_at IS NULL AND f.obs_day BETWEEN DATE '2024-01-15' AND DATE '2024-03-10'
	GROUP BY 1, 2
	UNION ALL
	SELECT 'w2' AS win, COALESCE(l.group_label, e.key) AS grp_lbl,
	       round(avg((e.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	       count(DISTINCT f.row_id) AS n_rows,
	       count(*) FILTER (WHERE (e.value #>> '{}')::float8 >= 12) AS hi_cnt
	FROM facts f
	CROSS JOIN LATERAL jsonb_each(f.metrics) e
	LEFT JOIN dim_lookup l ON l.g1 = f.g1 AND l.metric_key = e.key
	WHERE f.archived_at IS NULL AND f.obs_day BETWEEN DATE '2024-02-15' AND DATE '2024-04-10'
	GROUP BY 1, 2
	$q$ AS txt
), p AS (
	SELECT public.explain_sift(txt) AS j, public.check_parity(txt) AS diff FROM q
), arms AS (
	SELECT n FROM p, LATERAL jsonb_path_query(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")') n
)
SELECT
	(SELECT diff FROM p),
	count(*) >= 2,
	bool_and((n ->> 'Derived Index') IN ('facts_map_preagg_day', 'facts_map_preagg_month')),
	bool_and(COALESCE((n #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0) > 0)
FROM arms;
SQL
) || bail "overlapping UNION ALL fused arms check"
check "overlapping UNION ALL fused arms preserve multiplicity, hit daily map preagg, and match heap" test "$out" = '0|t|t|t'

# 4. Two-window UNION ALL inside CTE (rewritten to range_dim + vqual) with hashed CASE SubPlan and unmatched LEFT JOIN
# Use a denser fixture so stored daily cells are fewer than raw elements and cost chooses stored preagg.
sql mup <<'SQL' >/dev/null || bail "create dense fixture"
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;

CREATE TABLE facts_dense (LIKE facts INCLUDING DEFAULTS INCLUDING CONSTRAINTS);
INSERT INTO facts_dense
SELECT i,
       1 + (i % 60),
       DATE '2024-01-01' + ((i / 180) % 180),
       i % 2,
       jsonb_build_object(
           'm_a', ((i * 7) % 17)::float8,
           'm_b', ((i * 11) % 13)::float8,
           'k_unmatched', ((i * 5) % 19)::float8
       ),
       CASE WHEN i % 41 = 0 THEN TIMESTAMP '2025-01-01 00:00:00' END
FROM generate_series(0, 32767) i;

CREATE INDEX facts_dense_col ON facts_dense USING sift_col (row_id, entity_id, obs_day, g1, metrics, archived_at)
WITH (key_order = 'obs_day, entity_id', paths = 'metrics.* float8', preagg = 'off', track_changes = 'row_id');

CREATE INDEX facts_dense_map_preagg_day ON facts_dense USING sift_preagg (entity_id, obs_day, g1)
WITH (base = 'facts_dense_col', unnest = 'metrics.*',
      measures = 'avg(value), count(distinct row_id), count(distinct entity_id), buckets(value, 4, 12), per_fact',
      granularity = 'granule')
WHERE archived_at IS NULL;

CREATE INDEX facts_dense_map_preagg_month ON facts_dense USING sift_preagg (entity_id, date_trunc('month', obs_day::timestamp), g1)
WITH (base = 'facts_dense_col', unnest = 'metrics.*',
      measures = 'avg(value), count(distinct row_id), count(distinct entity_id), buckets(value, 4, 12), per_fact',
      granularity = 'granule')
WHERE archived_at IS NULL;

VACUUM (FREEZE, ANALYZE) facts_dense;
SQL

out=$(sql mup <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET jit = off;
WITH q AS (
	SELECT $q$
	WITH selected_entities AS MATERIALIZED (
		SELECT e.entity_id, e.region_code
		FROM dim_entities e
		WHERE e.entity_id IN (SELECT entity_id FROM dim_pairs WHERE cohort_id = 1)
	), trace AS NOT MATERIALIZED (
		SELECT f.row_id, f.entity_id, f.g1, f.metrics, 0 AS run,
		       CASE WHEN se.region_code IN (SELECT region_code FROM dim_regions WHERE region_group = 'north')
		            THEN jsonb_build_object('reg', se.region_code) END AS tag
		FROM facts_dense f JOIN selected_entities se ON se.entity_id = f.entity_id
		WHERE f.archived_at IS NULL AND f.obs_day BETWEEN DATE '2024-01-10' AND DATE '2024-02-05'
		UNION ALL
		SELECT f.row_id, f.entity_id, f.g1, f.metrics, 1 AS run,
		       CASE WHEN se.region_code IN (SELECT region_code FROM dim_regions WHERE region_group = 'north')
		            THEN jsonb_build_object('reg', se.region_code) END AS tag
		FROM facts_dense f JOIN selected_entities se ON se.entity_id = f.entity_id
		WHERE f.archived_at IS NULL AND f.obs_day BETWEEN DATE '2024-04-10' AND DATE '2024-05-05'
	), decoded AS (
		SELECT t.row_id, t.entity_id, t.run, t.tag,
		       COALESCE(l.group_label, e.key) AS grp_lbl,
		       CASE WHEN l.group_label IS NOT NULL THEN nullif(l.sub_label, '') ELSE 'none' END AS sub_lbl,
		       (e.value #>> '{}')::float8 AS v
		FROM trace t
		CROSS JOIN LATERAL jsonb_each(t.metrics) e
		LEFT JOIN dim_lookup l ON l.g1 = t.g1 AND l.metric_key = e.key
	)
	SELECT run, tag, grp_lbl, sub_lbl,
	       round(avg(v)::numeric, 6) AS avg_v,
	       count(DISTINCT row_id) AS n_rows,
	       count(DISTINCT entity_id) AS n_ent,
	       count(DISTINCT row_id) FILTER (WHERE v >= 12) AS hi_rows,
	       count(DISTINCT row_id) FILTER (WHERE v < 4) AS lo_rows
	FROM decoded
	GROUP BY 1, 2, 3, 4
	$q$ AS txt
), p AS (
	SELECT public.explain_sift(txt) AS j, public.check_parity(txt) AS diff FROM q
), node AS (
	SELECT jsonb_path_query_first(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")') AS n,
	       j, diff FROM p
)
SELECT
	diff,
	COALESCE((n #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0) > 0,
	NOT EXISTS (
		SELECT FROM jsonb_array_elements(COALESCE(j #> '{0,Sift Refusals}', '[]'::jsonb)) r
		WHERE r ->> 'Candidate Index' = 'facts_dense_map_preagg_day' AND r ->> 'Slug' = 'derived_shape'
	)
FROM node;
SQL
) || bail "two-window CTE range_dim check"
check "two-window CTE with hashed CASE SubPlan hits stored preagg without derived_shape refusal and matches heap" test "$out" = '0|t|t'

# 4b. Sparse fixture keeps cost refusal covered explicitly
out=$(sql mup <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET jit = off;
WITH q AS (
	SELECT $q$
	WITH selected_entities AS MATERIALIZED (
		SELECT e.entity_id, e.region_code
		FROM dim_entities e
		WHERE e.entity_id IN (SELECT entity_id FROM dim_pairs WHERE cohort_id = 1)
	), trace AS NOT MATERIALIZED (
		SELECT f.row_id, f.entity_id, f.g1, f.metrics, 0 AS run,
		       CASE WHEN se.region_code IN (SELECT region_code FROM dim_regions WHERE region_group = 'north')
		            THEN jsonb_build_object('reg', se.region_code) END AS tag
		FROM facts f JOIN selected_entities se ON se.entity_id = f.entity_id
		WHERE f.archived_at IS NULL AND f.obs_day BETWEEN DATE '2024-01-10' AND DATE '2024-02-05'
		UNION ALL
		SELECT f.row_id, f.entity_id, f.g1, f.metrics, 1 AS run,
		       CASE WHEN se.region_code IN (SELECT region_code FROM dim_regions WHERE region_group = 'north')
		            THEN jsonb_build_object('reg', se.region_code) END AS tag
		FROM facts f JOIN selected_entities se ON se.entity_id = f.entity_id
		WHERE f.archived_at IS NULL AND f.obs_day BETWEEN DATE '2024-04-10' AND DATE '2024-05-05'
	), decoded AS (
		SELECT t.row_id, t.entity_id, t.run, t.tag,
		       COALESCE(l.group_label, e.key) AS grp_lbl,
		       CASE WHEN l.group_label IS NOT NULL THEN nullif(l.sub_label, '') ELSE 'none' END AS sub_lbl,
		       (e.value #>> '{}')::float8 AS v
		FROM trace t
		CROSS JOIN LATERAL jsonb_each(t.metrics) e
		LEFT JOIN dim_lookup l ON l.g1 = t.g1 AND l.metric_key = e.key
	)
	SELECT run, tag, grp_lbl, sub_lbl,
	       round(avg(v)::numeric, 6) AS avg_v,
	       count(DISTINCT row_id) AS n_rows,
	       count(DISTINCT entity_id) AS n_ent,
	       count(DISTINCT row_id) FILTER (WHERE v >= 12) AS hi_rows,
	       count(DISTINCT row_id) FILTER (WHERE v < 4) AS lo_rows
	FROM decoded
	GROUP BY 1, 2, 3, 4
	$q$ AS txt
), p AS (
	SELECT public.explain_sift(txt) AS j, public.check_parity(txt) AS diff FROM q
), node AS (
	SELECT jsonb_path_query_first(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")') AS n,
	       j, diff FROM p
)
SELECT
	diff,
	EXISTS (
		SELECT FROM jsonb_array_elements(COALESCE(j #> '{0,Sift Refusals}', '[]'::jsonb)) r
		WHERE r ->> 'Candidate Index' = 'facts_map_preagg_day' AND r ->> 'Slug' = 'cost'
	),
	(n #>> '{Sift,Derived Coverage,Fallback Reason}') = 'cube_cost_exceeds_raw'
FROM node;
SQL
) || bail "sparse two-window CTE cost refusal check"
check "sparse two-window CTE refuses daily map preagg with cost / cube_cost_exceeds_raw and matches heap" test "$out" = '0|t|t'

# 5. Monthly-only preagg with partial-month window exercises boundary residual cleanly with exact parity
out=$(sql mup <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET jit = off;
BEGIN;
DROP INDEX facts_map_preagg_day;
WITH q AS (
	SELECT $q$
	SELECT COALESCE(l.group_label, e.key) AS grp_lbl,
	       round(avg((e.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	       count(DISTINCT f.row_id) AS n_rows
	FROM facts f
	CROSS JOIN LATERAL jsonb_each(f.metrics) e
	LEFT JOIN dim_lookup l ON l.g1 = f.g1 AND l.metric_key = e.key
	WHERE f.archived_at IS NULL AND f.obs_day BETWEEN DATE '2024-01-15' AND DATE '2024-03-15'
	GROUP BY 1
	$q$ AS txt
), p AS (
	SELECT public.explain_sift(txt) AS j, public.check_parity(txt) AS diff FROM q
), node AS (
	SELECT jsonb_path_query_first(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")') AS n,
	       diff FROM p
)
SELECT
	diff,
	COALESCE((n #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0) > 0,
	COALESCE((n #>> '{Sift,Derived Coverage,Residual Granules}')::int, 0) > 0
FROM node;
ROLLBACK;
SQL
) || bail "monthly boundary residual check"
check "monthly-only preagg answers interior granules from stored and partial boundary granules via residual with exact parity" test "$out" = '0|t|t'

# 6. Uncommitted DELETE in READ COMMITTED: residual/live handling keeps exact parity on both ordinary & fused UNION ALL
out=$(sql mup <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET jit = off;
BEGIN;
DELETE FROM facts WHERE row_id % 500 = 0;
SELECT public.check_parity($q$
	SELECT 0 AS arm, COALESCE(l.group_label, e.key) AS grp_lbl,
	       round(avg((e.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	       count(DISTINCT f.row_id) AS n_rows
	FROM facts f
	CROSS JOIN LATERAL jsonb_each(f.metrics) e
	LEFT JOIN dim_lookup l ON l.g1 = f.g1 AND l.metric_key = e.key
	WHERE f.archived_at IS NULL AND f.obs_day BETWEEN DATE '2024-01-01' AND DATE '2024-02-29'
	GROUP BY 1, 2
	UNION ALL
	SELECT 1 AS arm, COALESCE(l.group_label, e.key) AS grp_lbl,
	       round(avg((e.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	       count(DISTINCT f.row_id) AS n_rows
	FROM facts f
	CROSS JOIN LATERAL jsonb_each(f.metrics) e
	LEFT JOIN dim_lookup l ON l.g1 = f.g1 AND l.metric_key = e.key
	WHERE f.archived_at IS NULL AND f.obs_day BETWEEN DATE '2024-02-01' AND DATE '2024-03-31'
	GROUP BY 1, 2
$q$);
ROLLBACK;
SQL
) || bail "live delete parity check"
check "fused UNION ALL with uncommitted deletes maintains exact heap parity" test "$out" = '0'

# 7. Exact refusal slug when partial index predicate is NOT satisfied (predicate, not derived_shape)
out=$(sql mup <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET jit = off;
WITH p AS (
	SELECT public.explain_sift($q$
		SELECT e.key, count(*)
		FROM facts f
		CROSS JOIN LATERAL jsonb_each(f.metrics) e
		GROUP BY 1
	$q$) AS j
)
SELECT EXISTS (
	SELECT FROM p, LATERAL jsonb_array_elements(COALESCE(j #> '{0,Sift Refusals}', '[]'::jsonb)) r
	WHERE r ->> 'Candidate Index' = 'facts_map_preagg_day'
	  AND r ->> 'Slug' = 'predicate'
);
SQL
) || bail "exact predicate refusal slug check"
check "unmatched partial-index predicate reports exact predicate refusal slug (not derived_shape)" test "$out" = 't'

node_stop mup
