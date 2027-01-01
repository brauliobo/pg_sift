-- Partial-month em_day_masks execution, raised DIST_FALLBACK_MAX_MEMBERS (>512),
-- and fast batched entity_month distinct counts in Sift Scope Summary.
\pset format unaligned
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE members (
    id int PRIMARY KEY,
    attr text NOT NULL,
    cat text NOT NULL
);

CREATE TABLE pairs (
    member_id int NOT NULL,
    group_id int NOT NULL
);
CREATE UNIQUE INDEX pairs_group_member_idx ON pairs (group_id, member_id);

CREATE TABLE metric_map (
    k text NOT NULL,
    mapped_cat text NOT NULL,
    mapped_sub text
);

CREATE TABLE facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    dt date NOT NULL,
    dim1 int NOT NULL,
    metrics jsonb NOT NULL,
    deleted_at timestamp
);

-- 650 members:
--   group 1: 1..60
--   group 2: 1..600 (> 512 active members)
INSERT INTO members (id, attr, cat)
SELECT
    g,
    CASE WHEN g % 3 = 0 THEN 'A' WHEN g % 3 = 1 THEN 'B' ELSE 'C' END,
    'C' || (g % 4)
FROM generate_series(1, 650) g;

INSERT INTO pairs (member_id, group_id)
SELECT g, 1 FROM generate_series(1, 60) g
UNION ALL
SELECT g, 2 FROM generate_series(1, 600) g;

INSERT INTO metric_map (k, mapped_cat, mapped_sub) VALUES
    ('k1', 'M1', 'S1'),
    ('k2', 'M2', NULL),
    ('k3', 'M1', 'S2');

-- 48,000 facts across 600 members x 3 months (2025-10..2025-12).
-- Sparse keys (k2/k3 present on subsets of rows/days) ensure count(DISTINCT member_id)
-- requires per-member presence rather than dset[0].
INSERT INTO facts (id, member_id, dt, dim1, metrics, deleted_at)
SELECT
    g,
    1 + ((g - 1) % 600),
    DATE '2025-10-01' + ((g * 7) % 92),
    1 + ((g / 2) % 2),
    CASE
        WHEN g % 5 = 0 THEN jsonb_build_object(
            'k1', round((4.0 + (g % 60) / 10.0)::numeric, 1)
        )
        WHEN g % 3 = 0 THEN jsonb_build_object(
            'k1', round((4.0 + (g % 60) / 10.0)::numeric, 1),
            'k2', round((5.0 + ((g * 3) % 50) / 10.0)::numeric, 1)
        )
        ELSE jsonb_build_object(
            'k1', round((4.0 + (g % 60) / 10.0)::numeric, 1),
            'k2', round((5.0 + ((g * 3) % 50) / 10.0)::numeric, 1),
            'k3', round((6.0 + ((g * 5) % 40) / 10.0)::numeric, 1)
        )
    END,
    CASE WHEN g % 40 = 0 THEN TIMESTAMP '2026-01-01 00:00:00' ELSE NULL END
FROM generate_series(1, 48000) g;

VACUUM (FREEZE, ANALYZE) members, pairs, metric_map, facts;

CREATE INDEX facts_col ON facts USING sift_col (
    id, member_id, dt, dim1, metrics, deleted_at
) WITH (
    key_order = 'member_id, dt',
    paths = 'metrics.* float8',
    preagg = basic
);

CREATE INDEX facts_scope ON facts USING sift_scope (member_id, dt) WITH (
    base = facts_col,
    pairs = 'pairs(member_id, group_id) using pairs_group_member_idx',
    dims = 'dim1',
    measures = 'dim1, metrics.*: [6.0, 8.0]'
) WHERE deleted_at IS NULL;

ANALYZE members, pairs, metric_map, facts;

SELECT entity_month_raw_bytes > 0 AS has_entity_month
FROM sift.scope_section_sizes('facts_scope');

CREATE FUNCTION pg_temp.sedm_check(q text, expect_stored boolean, check_slices boolean DEFAULT false)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    p jsonb;
    d1 int;
    d2 int;
    n_summary int;
    stored int;
    raw int;
    src text;
    fb text;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE sedm_want AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL random_page_cost = 0.01;
    SET LOCAL cpu_operator_cost = 0.00001;
    SET LOCAL cpu_tuple_cost = 1;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE sedm_got AS ' || q INTO j;

    SELECT count(*) INTO d1 FROM (TABLE sedm_want EXCEPT ALL TABLE sedm_got) x;
    SELECT count(*) INTO d2 FROM (TABLE sedm_got EXCEPT ALL TABLE sedm_want) x;
    DROP TABLE sedm_want, sedm_got;

    p := j #> '{0,Plan}';
    n_summary := coalesce((SELECT count(*) FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")') x), 0);
    stored := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') x), 0);
    raw := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Sift"."Granules"."Scanned"') x), 0);
    src := coalesce((SELECT string_agg(x #>> '{}', ',') FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")."Scope Source"') x), '');
    fb := coalesce((SELECT string_agg(x #>> '{}', ',') FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")."Scope Fallback"') x), '');

    IF d1 <> 0 OR d2 <> 0 THEN
        RETURN format('DIFF=%s/%s', d1, d2);
    END IF;
    IF expect_stored AND (n_summary = 0 OR stored = 0 OR raw > 0 OR src NOT LIKE '%Stored summary%') THEN
        RETURN format('NO_STORED summary=%s stored=%s raw=%s src=%s fb=%s', n_summary, stored, raw, src, fb);
    END IF;
    IF check_slices AND NOT jsonb_path_exists(p,
        'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary" && @."Month Slices Rebuilt From Rows" == 0)')
    THEN
        RETURN 'expected day masks without rebuilding month slices';
    END IF;
    RETURN 'ok';
END $$;

-- Case 1: Partial-month 2-period rolling window (Nov 15..Dec 15 vs Oct 15..Nov 14)
-- with jsonb_each(metrics) + LEFT JOIN metric_map + count(DISTINCT member_id)
-- on a filtered MATERIALIZED member CTE.
SELECT pg_temp.sedm_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 2)
      AND attr IN ('A', 'B')
),
scoped AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'p0'::text AS period
    FROM facts f
    JOIN target_members tm ON tm.id = f.member_id
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-11-15' AND f.dt <= DATE '2025-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'p1'::text AS period
    FROM facts f
    JOIN target_members tm ON tm.id = f.member_id
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-10-15' AND f.dt <= DATE '2025-11-14'
)
SELECT
    s.period,
    coalesce(mm.mapped_cat, r.key) AS cat,
    mm.mapped_sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT s.member_id) AS mem_cnt
FROM scoped s
CROSS JOIN LATERAL jsonb_each(s.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.k = r.key
GROUP BY 1, 2, 3
ORDER BY 1, 2, 3
$q$, true) AS case1_partial_2p_mat_cte;

-- Case 2a: Single-month on scope with 600 active members (> 512, tests raised DIST_FALLBACK_MAX_MEMBERS).
SELECT pg_temp.sedm_check($q$
SELECT
    coalesce(mm.mapped_cat, r.key) AS cat,
    mm.mapped_sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.k = r.key
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 2)
GROUP BY 1, 2
ORDER BY 1, 2
$q$, true) AS case2_large_scope_whole_month;

-- Case 2b: Partial-month on scope with 600 active members (> 512).
SELECT pg_temp.sedm_check($q$
SELECT
    coalesce(mm.mapped_cat, r.key) AS cat,
    mm.mapped_sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.k = r.key
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-15' AND f.dt <= DATE '2025-12-15'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 2)
GROUP BY 1, 2
ORDER BY 1, 2
$q$, true, true) AS case2_large_scope_partial_month;

-- Case 3: Partial-month with GROUP BY members.cat + jsonb_each + LEFT JOIN metric_map
-- + count(DISTINCT member_id).
SELECT pg_temp.sedm_check($q$
SELECT
    m.cat,
    coalesce(mm.mapped_cat, r.key) AS mcat,
    mm.mapped_sub AS msub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN members m ON m.id = f.member_id
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.k = r.key
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-15' AND f.dt <= DATE '2025-12-15'
  AND m.id IN (SELECT member_id FROM pairs WHERE group_id = 1)
GROUP BY 1, 2, 3
ORDER BY 1, 2, 3
$q$, true) AS case3_partial_group_member_cat;

DROP TABLE facts, metric_map, pairs, members;
DROP EXTENSION pg_sift;
