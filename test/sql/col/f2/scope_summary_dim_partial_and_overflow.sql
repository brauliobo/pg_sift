-- Partial-month has_dim_usage lookup distinct, by_month partial member read,
-- and large-scope (> DIST_FALLBACK_MAX_MEMBERS) entity_month distinct counts.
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
    dim1 int NOT NULL,
    k text NOT NULL,
    grp text NOT NULL,
    sub text,
    PRIMARY KEY (dim1, k)
);

CREATE TABLE facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    dt date NOT NULL,
    dim1 int NOT NULL,
    metrics jsonb NOT NULL,
    deleted_at timestamp
);

-- 4,200 members:
--   group 1: 60 members spread across 1..4200
--   group 2: all 4,200 members (> DIST_FALLBACK_MAX_MEMBERS = 4096)
INSERT INTO members (id, attr, cat)
SELECT
    g,
    CASE WHEN g % 84 = 0 THEN 'A' WHEN g % 2 = 0 THEN 'B' ELSE 'C' END,
    'C' || (g % 4)
FROM generate_series(1, 4200) g;

INSERT INTO pairs (member_id, group_id)
SELECT g, 1 FROM generate_series(1, 4200) g WHERE g % 70 = 0
UNION ALL
SELECT g, 2 FROM generate_series(1, 4200) g;

INSERT INTO metric_map (dim1, k, grp, sub) VALUES
    (1, 'k1', 'M1', 'S1'),
    (1, 'k2', 'M2', NULL),
    (1, 'k3', 'M1', 'S2'),
    (2, 'k1', 'M1', 'S1'),
    (2, 'k2', 'M3', 'S3'),
    (2, 'k3', 'M2', NULL);

-- Facts across Oct-Dec 2025 for group 1 (60 members) + dense Nov 2025 facts for
-- all 4,200 members so entity_month is built and group 2 exceeds 4096 active members.
INSERT INTO facts (id, member_id, dt, dim1, metrics, deleted_at)
SELECT
    g,
    ((g - 1) % 60 + 1) * 70,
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
    CASE WHEN g % 40 = 0 THEN TIMESTAMP '2026-01-01 00:00:00' ELSE NULL::timestamp END
FROM generate_series(1, 9000) g
UNION ALL
SELECT
    9000 + g,
    1 + ((g - 1) % 4200),
    DATE '2025-11-16' + (g % 14),
    1 + (g % 2),
    CASE
        WHEN g % 3 = 0 THEN jsonb_build_object('k1', 7.5)
        ELSE jsonb_build_object('k1', 7.5, 'k2', 6.5)
    END,
    NULL::timestamp
-- 100,000 rows exceed the 50k budget to overflow DIST_FALLBACK_MAX_MEMBERS in the large-scope entity_month dset path.
FROM generate_series(1, 100000) g;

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

CREATE FUNCTION pg_temp.sdpo_check(q text)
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
    EXECUTE 'CREATE TEMP TABLE sdpo_want AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE sdpo_got AS ' || q INTO j;

    SELECT count(*) INTO d1 FROM (TABLE sdpo_want EXCEPT ALL TABLE sdpo_got) x;
    SELECT count(*) INTO d2 FROM (TABLE sdpo_got EXCEPT ALL TABLE sdpo_want) x;
    DROP TABLE sdpo_want, sdpo_got;

    p := j #> '{0,Plan}';
    n_summary := coalesce((SELECT count(*) FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")') x), 0);
    stored := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') x), 0);
    raw := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Sift"."Granules"."Scanned"') x), 0);
    src := coalesce((SELECT string_agg(x #>> '{}', ',') FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")."Scope Source"') x), '');
    fb := coalesce((SELECT string_agg(x #>> '{}', ',') FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")."Scope Fallback"') x), '');

    IF d1 <> 0 OR d2 <> 0 THEN
        RETURN format('DIFF=%s/%s', d1, d2);
    END IF;
    IF n_summary = 0 OR stored = 0 OR raw > 0 OR src NOT LIKE '%Stored summary%' OR fb <> '' THEN
        RETURN format('NO_STORED summary=%s stored=%s raw=%s src=%s fb=%s', n_summary, stored, raw, src, fb);
    END IF;
    RETURN 'ok';
END $$;

-- Case 1: Large scope (4,200 members > DIST_FALLBACK_MAX_MEMBERS) on whole-month
-- with jsonb_each(metrics) + LEFT JOIN metric_map ON mm.dim1 = f.dim1 AND mm.k = r.key
-- (has_dim_usage == true) + count(DISTINCT member_id).
SELECT pg_temp.sdpo_check($q$
SELECT
    coalesce(mm.grp, r.key) AS grp,
    mm.sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.key
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 2)
GROUP BY 1, 2
ORDER BY 1, 2
$q$) AS case1_large_whole_month_dim_lookup;

-- Case 2: Large scope (4,200 members > DIST_FALLBACK_MAX_MEMBERS) on partial-month
-- 2-period rolling window (Nov 15..Dec 15 vs Oct 15..Nov 14) with has_dim_usage == true
-- + count(DISTINCT member_id).
SELECT pg_temp.sdpo_check($q$
WITH scoped AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'p0'::text AS period
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-11-15' AND f.dt <= DATE '2025-12-15'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 2)
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'p1'::text AS period
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-10-15' AND f.dt <= DATE '2025-11-14'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 2)
)
SELECT
    s.period,
    coalesce(mm.grp, r.key) AS grp,
    mm.sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT s.member_id) AS mem_cnt
FROM scoped s
CROSS JOIN LATERAL jsonb_each(s.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = s.dim1 AND mm.k = r.key
GROUP BY 1, 2, 3
ORDER BY 1, 2, 3
$q$) AS case2_large_partial_2p_dim_lookup;

-- Case 3: Partial-month GROUP BY date_trunc('month', dt) with filtered MATERIALIZED
-- member CTE (50 surviving members from large group 2) + has_dim_usage == true
-- + count(DISTINCT member_id).
SELECT pg_temp.sdpo_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 2)
      AND attr = 'A'
)
SELECT
    date_trunc('month', f.dt) AS mo,
    coalesce(mm.grp, r.key) AS grp,
    mm.sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.key
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-15' AND f.dt <= DATE '2025-12-15'
GROUP BY 1, 2, 3
ORDER BY 1, 2, 3
$q$) AS case3_partial_by_month_filtered_cte;

-- Case 3b: Partial-month spanning 3 months (Oct 15..Dec 15: whole Nov + partial Oct/Dec)
-- with GROUP BY date_trunc('month', dt) + filtered MATERIALIZED member CTE + has_dim_usage.
SELECT pg_temp.sdpo_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 2)
      AND attr = 'A'
)
SELECT
    date_trunc('month', f.dt) AS mo,
    coalesce(mm.grp, r.key) AS grp,
    mm.sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.key
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-10-15' AND f.dt <= DATE '2025-12-15'
GROUP BY 1, 2, 3
ORDER BY 1, 2, 3
$q$) AS case3b_partial_3mo_by_month_filtered_cte;

-- Case 4: Large scope (4,200 members) on whole-month without dim lookup
-- (!has_dim_usage, tests em_month_presence above DIST_FALLBACK_MAX_MEMBERS).
SELECT pg_temp.sdpo_check($q$
SELECT
    r.key AS k,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 2)
GROUP BY 1
ORDER BY 1
$q$) AS case4_large_whole_month_map_each;

DROP TABLE facts, metric_map, pairs, members;
DROP EXTENSION pg_sift;
