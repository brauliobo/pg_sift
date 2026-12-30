-- Sift Scope Summary Wave A unlocks:
--   1. Two-scope cover (has_cover_probe) + map_each + LEFT JOIN metric_map + 2-period UNION ALL
--   2. complete_map_meas with multiple non-map measures and sibling array path on base sift_col
--   3. GROUP BY date_trunc('month', dt) + map_each + LEFT JOIN metric_map + 2-period UNION ALL + count(DISTINCT member_id)
--   4. Scope dim GROUP BY (dim1, dim2) + map_each + LEFT JOIN metric_map + 2-period UNION ALL + count(DISTINCT member_id)
--   5. MATERIALIZED member CTE wrapping two-scope predicates + GROUP BY members.cat
\pset format unaligned
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE smtw_members (
    id int PRIMARY KEY,
    cat text NOT NULL,
    sub text NOT NULL
);

CREATE TABLE smtw_pairs (
    group_id int NOT NULL,
    member_id int NOT NULL,
    removed_at timestamp
);
CREATE UNIQUE INDEX smtw_pairs_active_idx
    ON smtw_pairs (group_id, member_id)
    WHERE removed_at IS NULL;

CREATE TABLE smtw_parent_pairs (
    parent_id int NOT NULL,
    member_id int NOT NULL,
    removed_at timestamp
);
CREATE UNIQUE INDEX smtw_parent_pairs_active_idx
    ON smtw_parent_pairs (parent_id, member_id)
    WHERE removed_at IS NULL;

-- Intentionally without a unique index: runtime uniqueness check accepts unique
-- lookup rows and falls back cleanly on duplicates.
CREATE TABLE smtw_metric_map (
    dim1 int NOT NULL,
    raw_key text NOT NULL,
    grp_name text NOT NULL,
    sub_name text
);

CREATE TABLE smtw_facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    dim1 int NOT NULL,
    dim2 text NOT NULL,
    dt date NOT NULL,
    val float8 NOT NULL,
    removed_at timestamp,
    metrics jsonb NOT NULL,
    items jsonb NOT NULL
);

INSERT INTO smtw_members (id, cat, sub)
SELECT g, 'C' || (g % 4), 'S' || (g % 2)
FROM generate_series(1, 50) g;

-- parent_id = 100 covers members 1..40
INSERT INTO smtw_parent_pairs (parent_id, member_id, removed_at)
SELECT 100, g, NULL FROM generate_series(1, 40) g;

-- group_id = 10 covers members 1..20 (strict subset of parent_id = 100)
INSERT INTO smtw_pairs (group_id, member_id, removed_at)
SELECT 10, g, NULL FROM generate_series(1, 20) g;

-- group_id = 11 covers members 31..50 (partial overlap with parent_id = 100)
INSERT INTO smtw_pairs (group_id, member_id, removed_at)
SELECT 11, g, NULL FROM generate_series(31, 50) g;

INSERT INTO smtw_metric_map (dim1, raw_key, grp_name, sub_name) VALUES
    (1, 'm0', 'G0', NULL),
    (1, 'm1', 'G1', 'S1'),
    (1, 'm2', 'G2', 'S2'),
    (1, 'm3', 'G3', NULL),
    (2, 'm0', 'G0', NULL),
    (2, 'm1', 'G1', 'S1'),
    (2, 'm2', 'G2', 'S2'),
    (2, 'm3', 'G3', NULL);

-- 10,000 rows across 50 members x 2 months = 100 entity-months (100 rows/slot).
INSERT INTO smtw_facts (id, member_id, dim1, dim2, dt, val, removed_at, metrics, items)
SELECT
    g,
    1 + (g % 50),
    1 + ((g / 2) % 2),
    'd' || (g % 3),
    CASE WHEN g <= 5000 THEN DATE '2025-11-01' + (g % 30)
         ELSE DATE '2024-11-01' + (g % 30) END,
    round((1.0 + (g % 90) / 10.0)::numeric, 1)::float8,
    NULL,
    jsonb_build_object(
        'm0', round((4.0 + (g % 60) / 10.0)::numeric, 1),
        'm1', round((5.0 + ((g * 3) % 50) / 10.0)::numeric, 1),
        'm2', round((6.0 + ((g * 5) % 40) / 10.0)::numeric, 1),
        'm3', round((7.0 + ((g * 7) % 30) / 10.0)::numeric, 1)
    ),
    jsonb_build_array(jsonb_build_object('score', round((6.0 + (g % 30) / 10.0)::numeric, 1)))
FROM generate_series(1, 10000) g;

VACUUM (FREEZE, ANALYZE) smtw_members, smtw_pairs, smtw_parent_pairs, smtw_metric_map, smtw_facts;

CREATE INDEX smtw_col ON smtw_facts USING sift_col (
    id, member_id, dim1, dim2, dt, val, removed_at, metrics, items
) WITH (
    key_order = 'member_id, dt',
    paths = 'metrics.* float8, items[].score float8',
    preagg = basic
);

CREATE INDEX smtw_parent_scope ON smtw_facts USING sift_scope (member_id, dt) WITH (
    base = smtw_col,
    pairs = 'smtw_parent_pairs(member_id, parent_id) using smtw_parent_pairs_active_idx',
    dims = 'dim1, dim2',
    measures = 'dim1, val, metrics.*: [6.0, 8.0]'
) WHERE removed_at IS NULL;

CREATE INDEX smtw_group_scope ON smtw_facts USING sift_scope (member_id, dt) WITH (
    base = smtw_col,
    pairs = 'smtw_pairs(member_id, group_id) using smtw_pairs_active_idx',
    dims = 'dim1, dim2',
    measures = 'dim1, val, metrics.*: [6.0, 8.0]'
) WHERE removed_at IS NULL;

ANALYZE smtw_members, smtw_pairs, smtw_parent_pairs, smtw_metric_map, smtw_facts;

SELECT entity_month_raw_bytes > 0 AS parent_has_em FROM sift.scope_section_sizes('smtw_parent_scope');
SELECT entity_month_raw_bytes > 0 AS group_has_em FROM sift.scope_section_sizes('smtw_group_scope');

CREATE FUNCTION pg_temp.smtw_check(q text, expect_stored boolean)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    p jsonb;
    d1 int;
    d2 int;
    n_summary int;
    stored int;
    raw int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE smtw_want AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE smtw_got AS ' || q INTO j;

    SELECT count(*) INTO d1 FROM (TABLE smtw_want EXCEPT ALL TABLE smtw_got) x;
    SELECT count(*) INTO d2 FROM (TABLE smtw_got EXCEPT ALL TABLE smtw_want) x;
    DROP TABLE smtw_want, smtw_got;

    p := j #> '{0,Plan}';
    n_summary := coalesce((SELECT count(*) FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")') x), 0);
    stored := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') x), 0);
    raw := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Sift"."Granules"."Scanned"') x), 0);

    IF d1 <> 0 OR d2 <> 0 THEN
        RETURN format('DIFF=%s/%s', d1, d2);
    END IF;
    IF expect_stored AND (n_summary = 0 OR stored = 0 OR raw > 0) THEN
        RETURN format('NO_STORED summary=%s stored=%s raw=%s', n_summary, stored, raw);
    END IF;
    IF NOT expect_stored AND stored > 0 THEN
        RETURN format('UNEXPECTED_STORED stored=%s', stored);
    END IF;
    RETURN 'ok';
END $$;

-- 1. Two-scope direct cover + 2-period UNION ALL + jsonb_each + LEFT JOIN metric_map + count(distinct member_id)
SELECT pg_temp.smtw_check($q$
WITH scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'current'::text AS period
    FROM smtw_facts f
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
      AND f.member_id IN (SELECT member_id FROM smtw_parent_pairs WHERE removed_at IS NULL AND parent_id IN (100))
      AND f.member_id IN (SELECT member_id FROM smtw_pairs WHERE removed_at IS NULL AND group_id IN (10))
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'previous'::text AS period
    FROM smtw_facts f
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2024-11-01' AND f.dt <= DATE '2024-11-30'
      AND f.member_id IN (SELECT member_id FROM smtw_parent_pairs WHERE removed_at IS NULL AND parent_id IN (100))
      AND f.member_id IN (SELECT member_id FROM smtw_pairs WHERE removed_at IS NULL AND group_id IN (10))
)
SELECT
    sf.period,
    coalesce(mm.grp_name, r.key) AS grp,
    mm.sub_name AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(DISTINCT sf.id) AS fact_cnt,
    count(DISTINCT sf.member_id) AS mem_cnt,
    count(DISTINCT sf.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
FROM scoped_facts sf
CROSS JOIN LATERAL jsonb_each(sf.metrics) AS r(key, value)
LEFT JOIN smtw_metric_map mm ON mm.dim1 = sf.dim1 AND mm.raw_key = r.key
GROUP BY 1, 2, 3
ORDER BY 1, 2, 3
$q$, true) AS twoscope_direct_2p_map_lookup;

-- 2. Two-scope MATERIALIZED member CTE + 2-period UNION ALL + jsonb_each + LEFT JOIN metric_map + count(distinct member_id)
SELECT pg_temp.smtw_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM smtw_members
    WHERE id IN (SELECT member_id FROM smtw_pairs WHERE removed_at IS NULL AND group_id = 10)
      AND id IN (SELECT member_id FROM smtw_parent_pairs WHERE removed_at IS NULL AND parent_id = 100)
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'current'::text AS period
    FROM smtw_facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'previous'::text AS period
    FROM smtw_facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2024-11-01' AND f.dt <= DATE '2024-11-30'
)
SELECT
    sf.period,
    coalesce(mm.grp_name, r.key) AS grp,
    mm.sub_name AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(DISTINCT sf.id) AS fact_cnt,
    count(DISTINCT sf.member_id) AS mem_cnt
FROM scoped_facts sf
CROSS JOIN LATERAL jsonb_each(sf.metrics) AS r(key, value)
LEFT JOIN smtw_metric_map mm ON mm.dim1 = sf.dim1 AND mm.raw_key = r.key
GROUP BY 1, 2, 3
ORDER BY 1, 2, 3
$q$, true) AS twoscope_mat_cte_2p_map_lookup;

-- 3. GROUP BY date_trunc('month', dt) + two-scope MATERIALIZED CTE + 2-period UNION ALL + map_each + LEFT JOIN metric_map + count(distinct member_id)
SELECT pg_temp.smtw_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM smtw_members
    WHERE id IN (SELECT member_id FROM smtw_pairs WHERE removed_at IS NULL AND group_id = 10)
      AND id IN (SELECT member_id FROM smtw_parent_pairs WHERE removed_at IS NULL AND parent_id = 100)
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.dt, f.metrics, 'current'::text AS period
    FROM smtw_facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.dt, f.metrics, 'previous'::text AS period
    FROM smtw_facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2024-11-01' AND f.dt <= DATE '2024-11-30'
)
SELECT
    sf.period,
    date_trunc('month', sf.dt) AS m,
    coalesce(mm.grp_name, r.key) AS grp,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(DISTINCT sf.id) AS fact_cnt,
    count(DISTINCT sf.member_id) AS mem_cnt
FROM scoped_facts sf
CROSS JOIN LATERAL jsonb_each(sf.metrics) AS r(key, value)
LEFT JOIN smtw_metric_map mm ON mm.dim1 = sf.dim1 AND mm.raw_key = r.key
GROUP BY 1, 2, 3
ORDER BY 1, 2, 3
$q$, true) AS twoscope_mat_cte_2p_month;

-- 4. Scope dim GROUP BY (dim1, dim2) + two-scope MATERIALIZED CTE + 2-period UNION ALL + map_each + LEFT JOIN metric_map + count(distinct member_id)
SELECT pg_temp.smtw_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM smtw_members
    WHERE id IN (SELECT member_id FROM smtw_pairs WHERE removed_at IS NULL AND group_id = 10)
      AND id IN (SELECT member_id FROM smtw_parent_pairs WHERE removed_at IS NULL AND parent_id = 100)
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.dim2, f.metrics, 'current'::text AS period
    FROM smtw_facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.dim2, f.metrics, 'previous'::text AS period
    FROM smtw_facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2024-11-01' AND f.dt <= DATE '2024-11-30'
)
SELECT
    sf.period,
    sf.dim1,
    sf.dim2,
    coalesce(mm.grp_name, r.key) AS grp,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(DISTINCT sf.id) AS fact_cnt,
    count(DISTINCT sf.member_id) AS mem_cnt
FROM scoped_facts sf
CROSS JOIN LATERAL jsonb_each(sf.metrics) AS r(key, value)
LEFT JOIN smtw_metric_map mm ON mm.dim1 = sf.dim1 AND mm.raw_key = r.key
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2, 3, 4
$q$, true) AS twoscope_mat_cte_2p_dims;

-- 5. GROUP BY members.cat + two-scope MATERIALIZED CTE + 2-period UNION ALL + map_each + LEFT JOIN metric_map + count(distinct member_id)
SELECT pg_temp.smtw_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM smtw_members
    WHERE id IN (SELECT member_id FROM smtw_pairs WHERE removed_at IS NULL AND group_id = 10)
      AND id IN (SELECT member_id FROM smtw_parent_pairs WHERE removed_at IS NULL AND parent_id = 100)
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics, tm.cat, 'current'::text AS period
    FROM smtw_facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics, tm.cat, 'previous'::text AS period
    FROM smtw_facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2024-11-01' AND f.dt <= DATE '2024-11-30'
)
SELECT
    sf.period,
    sf.cat,
    coalesce(mm.grp_name, r.key) AS grp,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(DISTINCT sf.id) AS fact_cnt,
    count(DISTINCT sf.member_id) AS mem_cnt
FROM scoped_facts sf
CROSS JOIN LATERAL jsonb_each(sf.metrics) AS r(key, value)
LEFT JOIN smtw_metric_map mm ON mm.dim1 = sf.dim1 AND mm.raw_key = r.key
GROUP BY 1, 2, 3
ORDER BY 1, 2, 3
$q$, true) AS twoscope_mat_cte_2p_member_cat;

-- 6. Single-scope + 2-period UNION ALL + date_trunc('month', dt) + dim1 + map_each + LEFT JOIN metric_map + count(distinct member_id)
SELECT pg_temp.smtw_check($q$
WITH scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.dt, f.metrics, 'current'::text AS period
    FROM smtw_facts f
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
      AND f.member_id IN (SELECT member_id FROM smtw_pairs WHERE removed_at IS NULL AND group_id IN (10))
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.dt, f.metrics, 'previous'::text AS period
    FROM smtw_facts f
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2024-11-01' AND f.dt <= DATE '2024-11-30'
      AND f.member_id IN (SELECT member_id FROM smtw_pairs WHERE removed_at IS NULL AND group_id IN (10))
)
SELECT
    sf.period,
    date_trunc('month', sf.dt) AS m,
    sf.dim1,
    coalesce(mm.grp_name, r.key) AS grp,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(DISTINCT sf.id) AS fact_cnt,
    count(DISTINCT sf.member_id) AS mem_cnt
FROM scoped_facts sf
CROSS JOIN LATERAL jsonb_each(sf.metrics) AS r(key, value)
LEFT JOIN smtw_metric_map mm ON mm.dim1 = sf.dim1 AND mm.raw_key = r.key
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2, 3, 4
$q$, true) AS singlescope_2p_month_dim1;

-- 7. Partial overlap two-scope MATERIALIZED CTE (strict subset of group_id=11) served via entity_month with exact parity
SELECT pg_temp.smtw_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM smtw_members
    WHERE id IN (SELECT member_id FROM smtw_pairs WHERE removed_at IS NULL AND group_id = 11)
      AND id IN (SELECT member_id FROM smtw_parent_pairs WHERE removed_at IS NULL AND parent_id = 100)
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'current'::text AS period
    FROM smtw_facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'previous'::text AS period
    FROM smtw_facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2024-11-01' AND f.dt <= DATE '2024-11-30'
)
SELECT
    sf.period,
    coalesce(mm.grp_name, r.key) AS grp,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(DISTINCT sf.id) AS fact_cnt,
    count(DISTINCT sf.member_id) AS mem_cnt
FROM scoped_facts sf
CROSS JOIN LATERAL jsonb_each(sf.metrics) AS r(key, value)
LEFT JOIN smtw_metric_map mm ON mm.dim1 = sf.dim1 AND mm.raw_key = r.key
GROUP BY 1, 2
ORDER BY 1, 2
$q$, true) AS twoscope_partial_overlap_subset;

-- 8. MATERIALIZED member CTE + 2-period UNION ALL + date_trunc('month', dt) + tm.cat + map_each + LEFT JOIN metric_map + count(distinct member_id)
SELECT pg_temp.smtw_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM smtw_members
    WHERE id IN (SELECT member_id FROM smtw_pairs WHERE removed_at IS NULL AND group_id = 10)
      AND id IN (SELECT member_id FROM smtw_parent_pairs WHERE removed_at IS NULL AND parent_id = 100)
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.dt, f.metrics, tm.cat, 'current'::text AS period
    FROM smtw_facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.dt, f.metrics, tm.cat, 'previous'::text AS period
    FROM smtw_facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2024-11-01' AND f.dt <= DATE '2024-11-30'
)
SELECT
    sf.period,
    date_trunc('month', sf.dt) AS m,
    sf.cat,
    coalesce(mm.grp_name, r.key) AS grp,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(DISTINCT sf.id) AS fact_cnt,
    count(DISTINCT sf.member_id) AS mem_cnt
FROM scoped_facts sf
CROSS JOIN LATERAL jsonb_each(sf.metrics) AS r(key, value)
LEFT JOIN smtw_metric_map mm ON mm.dim1 = sf.dim1 AND mm.raw_key = r.key
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2, 3, 4
$q$, true) AS twoscope_mat_cte_2p_month_member_cat;

-- 9. MATERIALIZED member CTE + plain map_each (no metric_map) + tm.cat + count(distinct member_id)
SELECT pg_temp.smtw_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM smtw_members
    WHERE id IN (SELECT member_id FROM smtw_pairs WHERE removed_at IS NULL AND group_id = 10)
      AND id IN (SELECT member_id FROM smtw_parent_pairs WHERE removed_at IS NULL AND parent_id = 100)
)
SELECT
    tm.cat,
    r.key,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(DISTINCT f.member_id) AS mem_cnt
FROM smtw_facts f
INNER JOIN target_members tm ON tm.id = f.member_id
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
WHERE f.removed_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1, 2
ORDER BY 1, 2
$q$, true) AS twoscope_mat_cte_1p_plain_map_cat;

-- 10. Partial overlap two-scope MATERIALIZED CTE with tm.cat served via entity_month with exact parity
SELECT pg_temp.smtw_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM smtw_members
    WHERE id IN (SELECT member_id FROM smtw_pairs WHERE removed_at IS NULL AND group_id = 11)
      AND id IN (SELECT member_id FROM smtw_parent_pairs WHERE removed_at IS NULL AND parent_id = 100)
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics, tm.cat, 'current'::text AS period
    FROM smtw_facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics, tm.cat, 'previous'::text AS period
    FROM smtw_facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2024-11-01' AND f.dt <= DATE '2024-11-30'
)
SELECT
    sf.period,
    sf.cat,
    coalesce(mm.grp_name, r.key) AS grp,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(DISTINCT sf.id) AS fact_cnt,
    count(DISTINCT sf.member_id) AS mem_cnt
FROM scoped_facts sf
CROSS JOIN LATERAL jsonb_each(sf.metrics) AS r(key, value)
LEFT JOIN smtw_metric_map mm ON mm.dim1 = sf.dim1 AND mm.raw_key = r.key
GROUP BY 1, 2, 3
ORDER BY 1, 2, 3
$q$, true) AS twoscope_partial_overlap_cat_subset;

DROP TABLE smtw_facts, smtw_metric_map, smtw_parent_pairs, smtw_pairs, smtw_members;
DROP EXTENSION pg_sift;
