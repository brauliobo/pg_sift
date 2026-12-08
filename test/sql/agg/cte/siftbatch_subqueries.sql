-- CTEs, derived tables (GROUP BY / LIMIT / WINDOW), UNION ALL (including AVG & COUNT(DISTINCT)),
-- IN (SELECT ...), EXISTS / NOT EXISTS, non-top-level Mark-Join unnesting (OR EXISTS / OR IN / correlated count),
-- and parallel SiftAggFuse staying vectorized in the SiftBatch pipeline with exact heap parity.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE dims (
    id int PRIMARY KEY,
    group_id int NOT NULL,
    label text NOT NULL,
    score int
);
CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int,
    group_id int,
    event_date date NOT NULL,
    metrics int,
    excl_col int NOT NULL
);
CREATE TABLE docs (
    id int PRIMARY KEY,
    entity_id int,
    group_id int,
    metrics int
);

INSERT INTO dims
SELECT g, 1 + (g % 15), 'lbl_' || (g % 10), CASE WHEN g % 9 = 0 THEN NULL ELSE g % 50 END
FROM generate_series(1, 200) g;

INSERT INTO facts
SELECT g,
       CASE WHEN g % 37 = 0 THEN NULL ELSE 1 + (g % 180) END,
       CASE WHEN g % 29 = 0 THEN NULL ELSE 1 + (g % 15) END,
       date '2025-01-01' + (g % 120),
       CASE WHEN g % 17 = 0 THEN NULL ELSE (g % 100) + 1 END,
       g % 7
FROM generate_series(1, 17000) g;

INSERT INTO docs
SELECT g,
       CASE WHEN g % 31 = 0 THEN NULL ELSE 1 + (g % 180) END,
       CASE WHEN g % 23 = 0 THEN NULL ELSE 1 + (g % 15) END,
       CASE WHEN g % 13 = 0 THEN NULL ELSE (g % 80) + 5 END
FROM generate_series(1, 3000) g;

SET sift.test_limits = 'f2_granule_rows=1024';
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, group_id, event_date, metrics, excl_col);
CREATE INDEX docs_col ON docs USING sift_col (id, entity_id, group_id, metrics);
RESET sift.test_limits;
VACUUM (FREEZE, ANALYZE) facts, docs, dims;

CREATE FUNCTION pg_temp.check_vec(q text, expect_parallel bool DEFAULT false, expect_fused bool DEFAULT false)
RETURNS TABLE (outer_sift bool, no_fallback bool, par_fused_ok bool, diff_rows bigint) LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
    par_ok bool;
    fused_ok bool;
BEGIN
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
    EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO diff_rows FROM ((TABLE r_off EXCEPT ALL TABLE r_on) UNION ALL (TABLE r_on EXCEPT ALL TABLE r_off)) d;
    WITH RECURSIVE
    all_nodes(n) AS (
        SELECT plan->0->'Plan'
        UNION ALL
        SELECT elem FROM all_nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    ),
    outer_ops(n) AS (
        SELECT plan->0->'Plan'
        UNION ALL
        SELECT elem
        FROM outer_ops, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
        WHERE n->>'Node Type' IN ('Append', 'Gather', 'Gather Merge', 'Subquery Scan', 'Result', 'Sort', 'Limit')
          AND COALESCE(elem->>'Parent Relationship', '') <> 'InitPlan'
    ),
    top_leaves AS (
        SELECT n FROM outer_ops
        WHERE n->>'Node Type' NOT IN ('Append', 'Gather', 'Gather Merge', 'Subquery Scan', 'Result', 'Sort', 'Limit')
    )
    SELECT
        COALESCE((SELECT count(*) > 0 AND bool_and(COALESCE(n->>'Custom Plan Provider', '') IN (
            'Sift Aggregate', 'Sift Batch Aggregate', 'Sift Hash Join', 'Sift Join Filter', 'Sift Window', 'Sift Top-N', 'Sift Streaming Aggregate'
        )) FROM top_leaves), false),
        NOT bool_or(n ? 'Execution Fallback'),
        (NOT expect_parallel) OR bool_or(
            COALESCE((n->>'Workers Launched')::int, 0) >= 1
            OR COALESCE((n->>'Folded By Threads')::int, 0) > 0
            OR COALESCE((n->'Sift'->>'Folded By Threads')::int, 0) > 0
            OR COALESCE((n->'Sift'->'Parallel'->>'Folded By Threads')::int, 0) > 0
        ),
        (NOT expect_fused) OR bool_or(
            COALESCE((n->>'Aggregates Sharing Scan')::int, 0) >= 2
        )
    INTO outer_sift, no_fallback, par_ok, fused_ok
    FROM all_nodes;
    par_fused_ok := par_ok AND fused_ok;
    DROP TABLE r_off, r_on;
    RETURN NEXT;
END $$;

SET sift.agg_force = on;

-- 1. WITH CTEs (inlined, multi-ref, MATERIALIZED) feeding SiftHashJoin & SiftBatchAgg
SELECT 'cte_materialized_join_agg' AS case_name, (pg_temp.check_vec($q$
    WITH hot AS MATERIALIZED (
        SELECT entity_id, sum(metrics) AS m_sum, count(*) AS cnt
        FROM facts
        WHERE excl_col < 4
        GROUP BY entity_id
    )
    SELECT d.label, count(*) AS entities, sum(h.m_sum) AS total_m
    FROM hot h
    JOIN dims d ON d.id = h.entity_id
    GROUP BY d.label
$q$)).*;

SELECT 'cte_multi_ref' AS case_name, (pg_temp.check_vec($q$
    WITH base AS (
        SELECT group_id, metrics FROM facts WHERE metrics IS NOT NULL
    )
    SELECT group_id, count(*) AS n, sum(metrics) AS s FROM base WHERE group_id <= 5 GROUP BY group_id
    UNION ALL
    SELECT group_id, count(*) AS n, sum(metrics) AS s FROM base WHERE group_id > 10 GROUP BY group_id
$q$)).*;

-- 2. Derived tables with GROUP BY, ORDER BY ... LIMIT, and WINDOW feeding outer Sift operators
SELECT 'derived_groupby' AS case_name, (pg_temp.check_vec($q$
    SELECT d.label, sum(s.total_m) AS grand_total, count(*) AS grp_cnt
    FROM (
        SELECT entity_id, sum(metrics) AS total_m FROM facts GROUP BY entity_id
    ) s
    JOIN dims d ON d.id = s.entity_id
    GROUP BY d.label
$q$)).*;

SELECT 'derived_limit' AS case_name, (pg_temp.check_vec($q$
    SELECT d.label, count(*) AS n, sum(s.metrics) AS total_m
    FROM (
        SELECT entity_id, metrics FROM facts ORDER BY id LIMIT 400
    ) s
    JOIN dims d ON d.id = s.entity_id
    GROUP BY d.label
$q$)).*;

SELECT 'derived_window' AS case_name, (pg_temp.check_vec($q$
    SELECT w.group_id, count(*) AS n, sum(w.metrics) AS total_m
    FROM (
        SELECT group_id, metrics, row_number() OVER (PARTITION BY group_id ORDER BY id) AS rn
        FROM facts
        WHERE id <= 800
    ) w
    WHERE w.rn <= 10
    GROUP BY w.group_id
$q$)).*;

-- 3. UNION ALL including AVG and COUNT(DISTINCT) and FILTER
SELECT 'union_all_avg' AS case_name, (pg_temp.check_vec($q$
    SELECT group_id, avg(metrics) AS avg_m, count(*) AS n
    FROM (
        SELECT group_id, metrics FROM facts WHERE excl_col < 3
        UNION ALL
        SELECT group_id, metrics FROM docs WHERE metrics > 10
    ) u
    GROUP BY group_id
$q$)).*;

SELECT 'union_all_count_distinct' AS case_name, (pg_temp.check_vec($q$
    SELECT group_id, count(DISTINCT entity_id) AS uniq_entities
    FROM (
        SELECT group_id, entity_id FROM facts WHERE excl_col < 4
        UNION ALL
        SELECT group_id, entity_id FROM docs
    ) u
    GROUP BY group_id
$q$)).*;

SELECT 'union_all_empty_arm_avg_distinct' AS case_name,
    outer_sift <> current_setting('sift.test_create_format1')::boolean AS expected_outer, no_fallback, par_fused_ok, diff_rows
FROM pg_temp.check_vec($q$
    SELECT group_id, avg(metrics) AS avg_m, count(DISTINCT entity_id) AS uniq_e
    FROM (
        SELECT group_id, entity_id, metrics FROM facts WHERE id < 0
        UNION ALL
        SELECT group_id, entity_id, metrics FROM docs WHERE metrics IS NOT NULL
    ) u
    GROUP BY group_id
$q$);

-- 4. IN (SELECT ...), EXISTS, NOT EXISTS, Mark-Join unnesting (OR EXISTS, OR IN), correlated count(*)
SELECT 'in_subquery' AS case_name, (pg_temp.check_vec($q$
    SELECT group_id, count(*) AS n, sum(metrics) AS total_m
    FROM facts
    WHERE entity_id IN (SELECT id FROM dims WHERE score > 20)
    GROUP BY group_id
$q$)).*;

SELECT 'exists_and_not_exists' AS case_name, (pg_temp.check_vec($q$
    SELECT f.group_id, count(*) AS n
    FROM facts f
    WHERE EXISTS (SELECT 1 FROM dims d WHERE d.id = f.entity_id AND d.score > 10)
      AND NOT EXISTS (SELECT 1 FROM dims d2 WHERE d2.id = f.entity_id AND d2.label = 'lbl_0')
    GROUP BY f.group_id
$q$)).*;

SELECT 'mark_join_or_exists' AS case_name, (pg_temp.check_vec($q$
    SELECT f.group_id, count(*) AS n, sum(f.metrics) AS total_m
    FROM facts f
    WHERE f.excl_col = 0
       OR EXISTS (SELECT 1 FROM dims d WHERE d.id = f.entity_id AND d.score >= 40)
    GROUP BY f.group_id
$q$)).*;

SELECT 'mark_join_or_in' AS case_name, (pg_temp.check_vec($q$
    SELECT f.group_id, count(*) AS n
    FROM facts f
    WHERE f.excl_col = 1
       OR f.entity_id IN (SELECT d.id FROM dims d WHERE d.score >= 35)
    GROUP BY f.group_id
$q$)).*;

SELECT 'correlated_count_unnest' AS case_name, (pg_temp.check_vec($q$
    SELECT f.id, (SELECT count(*) FROM dims d WHERE d.group_id = f.group_id AND d.score > 25) AS dim_cnt
    FROM facts f
    WHERE f.id <= 300
$q$)).*;

-- 5. Fused SiftAggFuse shared star scan + Parallel Sift Aggregate star scan
SELECT 'fuse_shared_star' AS case_name, (pg_temp.check_vec($q$
    SELECT 'a' AS arm, d.label, count(*) AS n, sum(f.metrics) AS s
    FROM facts f JOIN dims d ON d.id = f.entity_id WHERE f.excl_col < 3 GROUP BY d.label
    UNION ALL
    SELECT 'b' AS arm, d.label, count(*) AS n, sum(f.metrics) AS s
    FROM facts f JOIN dims d ON d.id = f.entity_id WHERE f.excl_col >= 3 GROUP BY d.label
$q$, false, true)).*;

SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;

SELECT 'parallel_fuse_shared_star' AS case_name, (pg_temp.check_vec($q$
    SELECT 'a' AS arm, d.label, count(*) AS n, sum(f.metrics) AS s
    FROM facts f JOIN dims d ON d.id = f.entity_id WHERE f.excl_col < 3 GROUP BY d.label
    UNION ALL
    SELECT 'b' AS arm, d.label, count(*) AS n, sum(f.metrics) AS s
    FROM facts f JOIN dims d ON d.id = f.entity_id WHERE f.excl_col >= 3 GROUP BY d.label
$q$, true, false)).*;

RESET min_parallel_index_scan_size;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
SET max_parallel_workers_per_gather = 0;

-- 6. Single-pass radix-grace spill (>= 2 spilling dims under work_mem = '64kB', 0 dim ExecReScan loops)
CREATE TABLE dim_wide_a (id int PRIMARY KEY, pad text NOT NULL);
CREATE TABLE dim_wide_b (id int PRIMARY KEY, pad text NOT NULL);
INSERT INTO dim_wide_a SELECT g, repeat(md5(g::text), 6) FROM generate_series(1, 1000) g;
INSERT INTO dim_wide_b SELECT g, repeat(md5((g + 5000)::text), 6) FROM generate_series(1, 1000) g;
VACUUM (FREEZE, ANALYZE) dim_wide_a, dim_wide_b;

CREATE FUNCTION pg_temp.check_subq_radix_spill(q text)
RETURNS TABLE (has_sift_node bool, spill_active bool, single_pass_no_rescan bool) LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
    mx int;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
    WITH RECURSIVE nodes(n) AS (
        SELECT plan->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        bool_or(n->>'Custom Plan Provider' IN ('Sift Aggregate', 'Sift Hash Join', 'Sift Batch Aggregate')),
        bool_or(
            COALESCE((n->>'Lookup Passes')::int, 0) > 1
            OR COALESCE((n->>'Spill Bytes')::bigint, 0) > 0
            OR COALESCE((n->>'Hash Partitions')::int, 0) > 1
            OR COALESCE((n->'Sift'->'I/O and Memory'->>'Spill Bytes')::bigint, 0) > 0
        ),
        COALESCE(max((n->>'Actual Loops')::int) FILTER (WHERE n->>'Relation Name' IN ('dim_wide_a', 'dim_wide_b')), 0)
    INTO has_sift_node, spill_active, mx
    FROM nodes;
    single_pass_no_rescan := mx <= 1;
    RETURN NEXT;
END $$;

SET work_mem = '64kB';
SELECT 'cte_two_dim_radix_spill' AS case_name,
       (pg_temp.check_vec($q$
           WITH f_sub AS (
               SELECT entity_id, group_id, metrics FROM facts WHERE metrics IS NOT NULL
           )
           SELECT left(a.pad, 4) AS ka, left(b.pad, 4) AS kb, count(*) AS n, sum(f.metrics) AS s
           FROM f_sub f
           JOIN dim_wide_a a ON a.id = f.entity_id
           JOIN dim_wide_b b ON b.id = f.group_id
           GROUP BY 1, 2
       $q$)).*,
       r.*
FROM pg_temp.check_subq_radix_spill($q$
    WITH f_sub AS (
        SELECT entity_id, group_id, metrics FROM facts WHERE metrics IS NOT NULL
    )
    SELECT left(a.pad, 4) AS ka, left(b.pad, 4) AS kb, count(*) AS n, sum(f.metrics) AS s
    FROM f_sub f
    JOIN dim_wide_a a ON a.id = f.entity_id
    JOIN dim_wide_b b ON b.id = f.group_id
    GROUP BY 1, 2
$q$) r;
RESET work_mem;

-- 7. Differential 3VL NULL tests (NOT IN, IS NULL, IS UNKNOWN, CASE WHEN x IN (...)) vs PG SeqScan
CREATE FUNCTION pg_temp.check_3vl_seq(q text)
RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    diff_rows bigint;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL enable_indexscan = off;
    SET LOCAL enable_indexonlyscan = off;
    SET LOCAL enable_bitmapscan = off;
    EXECUTE 'CREATE TEMP TABLE r_seq ON COMMIT DROP AS ' || q;
    RESET enable_indexscan;
    RESET enable_indexonlyscan;
    RESET enable_bitmapscan;
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'CREATE TEMP TABLE r_sift ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO diff_rows FROM ((TABLE r_seq EXCEPT ALL TABLE r_sift) UNION ALL (TABLE r_sift EXCEPT ALL TABLE r_seq)) d;
    DROP TABLE r_seq, r_sift;
    RETURN diff_rows;
END $$;

SELECT 'subq_3vl_not_in_rhs_null' AS case_name, pg_temp.check_3vl_seq($q$
    SELECT f.group_id, count(*) AS n FROM facts f WHERE f.entity_id NOT IN (SELECT d.score FROM dims d) GROUP BY f.group_id
$q$) AS diff_rows
UNION ALL
SELECT 'subq_3vl_not_in_rhs_nonnull', pg_temp.check_3vl_seq($q$
    SELECT f.group_id, count(*) AS n FROM facts f WHERE f.entity_id NOT IN (SELECT d.score FROM dims d WHERE d.score IS NOT NULL) GROUP BY f.group_id
$q$)
UNION ALL
SELECT 'subq_3vl_or_not_in_rhs_null', pg_temp.check_3vl_seq($q$
    SELECT f.group_id, count(*) AS n FROM facts f WHERE f.excl_col = 0 OR f.entity_id NOT IN (SELECT d.score FROM dims d) GROUP BY f.group_id
$q$)
UNION ALL
SELECT 'subq_3vl_in_is_null', pg_temp.check_3vl_seq($q$
    SELECT f.group_id, count(*) AS n FROM facts f WHERE (f.entity_id IN (SELECT d.score FROM dims d)) IS NULL GROUP BY f.group_id
$q$)
UNION ALL
SELECT 'subq_3vl_not_in_is_unknown', pg_temp.check_3vl_seq($q$
    SELECT f.group_id, count(*) AS n FROM facts f WHERE (f.entity_id NOT IN (SELECT d.score FROM dims d)) IS UNKNOWN GROUP BY f.group_id
$q$)
UNION ALL
SELECT 'subq_3vl_case_when_in', pg_temp.check_3vl_seq($q$
    SELECT CASE
               WHEN f.entity_id IN (SELECT d.score FROM dims d) THEN 'in'
               WHEN (f.entity_id IN (SELECT d.score FROM dims d)) IS UNKNOWN THEN 'unk'
               WHEN f.entity_id IS NULL THEN 'null_lhs'
               ELSE 'out'
           END AS cls,
           count(*) AS n
    FROM facts f
    GROUP BY 1
$q$);

RESET sift.agg_force;

DROP TABLE dim_wide_a, dim_wide_b, facts, docs, dims;
