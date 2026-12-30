-- Scope Summary with per-period shifted-month expressions:
--   CAST((CAST(date_trunc('month', f.dt) AS date) + interval) AS date)
-- across 2-period UNION ALL (both day-interval shifts collapsed to date+int4
-- and calendar-interval shifts):
--   1. map_each (jsonb_each(metrics)) + LEFT JOIN metric_map + count(DISTINCT member_id)
--      (+0 day / +365 days, +0 day / +31 days, +0 day / +1 year, +0 day / +1 month).
--   2. Same map_each + lookup + count(DISTINCT member_id) over a filtered
--      MATERIALIZED member CTE.
--   3. Scalar (non-map_each) 2-period UNION ALL with shifted-month bucket_date
--      and single-period direct date + int4 / date - int4 shifts.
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
    attr text NOT NULL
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
    sub text
);

CREATE TABLE facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    dt date NOT NULL,
    dim1 int NOT NULL,
    metrics jsonb NOT NULL,
    val float8 NOT NULL,
    deleted_at timestamp
);

INSERT INTO members (id, attr)
SELECT
    g,
    CASE WHEN g % 3 = 0 THEN 'A' WHEN g % 3 = 1 THEN 'B' ELSE 'C' END
FROM generate_series(1, 60) g;

INSERT INTO pairs (member_id, group_id)
SELECT g, 1 FROM generate_series(1, 45) g
UNION ALL
SELECT g, 2 FROM generate_series(31, 60) g;

INSERT INTO metric_map (dim1, k, grp, sub) VALUES
    (1, 'k1', 'G1', 'S1'),
    (1, 'k2', 'G2', NULL),
    (2, 'k1', 'G1', 'S2'),
    (2, 'k2', 'G2', NULL);

-- 4,800 rows across 60 members x 4 months (2025-10, 2025-11, 2024-10, 2024-11)
INSERT INTO facts (id, member_id, dt, dim1, metrics, val, deleted_at)
SELECT
    g,
    1 + (g % 60),
    CASE
        WHEN g <= 1200 THEN DATE '2025-11-01' + (g % 30)
        WHEN g <= 2400 THEN DATE '2025-10-01' + (g % 31)
        WHEN g <= 3600 THEN DATE '2024-11-01' + (g % 30)
        ELSE DATE '2024-10-01' + (g % 31)
    END,
    1 + ((g / 2) % 2),
    jsonb_build_object(
        'k1', round((4.0 + (g % 60) / 10.0)::numeric, 1),
        'k2', round((5.0 + ((g * 3) % 50) / 10.0)::numeric, 1)
    ),
    round((1.0 + (g % 90) / 10.0)::numeric, 1)::float8,
    CASE WHEN g % 30 = 0 THEN TIMESTAMP '2025-12-01 00:00:00' ELSE NULL END
FROM generate_series(1, 4800) g;

VACUUM (FREEZE, ANALYZE) members, pairs, metric_map, facts;

CREATE INDEX facts_col ON facts USING sift_col (
    id, member_id, dt, dim1, metrics, val, deleted_at
) WITH (
    key_order = 'member_id, dt',
    paths = 'metrics.* float8',
    preagg = basic
);

CREATE INDEX facts_preagg ON facts USING sift_preagg (
    member_id, dt, dim1
) WITH (
    base = facts_col,
    unnest = 'metrics.*'
) WHERE deleted_at IS NULL;

CREATE INDEX facts_scope ON facts USING sift_scope (member_id, dt) WITH (
    base = facts_col,
    pairs = 'pairs(member_id, group_id) using pairs_group_member_idx',
    dims = 'dim1',
    measures = 'dim1, val, metrics.*: [6.0, 8.0]'
) WHERE deleted_at IS NULL;

ANALYZE members, pairs, metric_map, facts;

SELECT entity_month_raw_bytes > 0 AS has_entity_month
FROM sift.scope_section_sizes('facts_scope');

CREATE FUNCTION pg_temp.smm_check(q text, expect_stored boolean)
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
    EXECUTE 'CREATE TEMP TABLE smm_want AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE smm_got AS ' || q INTO j;

    SELECT count(*) INTO d1 FROM (TABLE smm_want EXCEPT ALL TABLE smm_got) x;
    SELECT count(*) INTO d2 FROM (TABLE smm_got EXCEPT ALL TABLE smm_want) x;
    DROP TABLE smm_want, smm_got;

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

-- 1a. 2-period UNION ALL (+0 day / +365 days -> date+int4) + map_each + lookup + count(DISTINCT member_id)
SELECT pg_temp.smm_check($q$
WITH scoped AS NOT MATERIALIZED (
    SELECT
        f.id, f.member_id, f.dim1, f.metrics,
        'current'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('0 day' AS interval)) AS date) AS bucket_date
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-10-01' AND f.dt <= DATE '2025-11-30'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
    UNION ALL
    SELECT
        f.id, f.member_id, f.dim1, f.metrics,
        'previous'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('365 days' AS interval)) AS date) AS bucket_date
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2024-10-01' AND f.dt <= DATE '2024-11-30'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
)
SELECT
    s.bucket_period,
    s.bucket_date,
    coalesce(mm.grp, r.key) AS grp,
    mm.sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT s.member_id) AS mem_cnt
FROM scoped s
CROSS JOIN LATERAL jsonb_each(s.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = s.dim1 AND mm.k = r.key
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2, 3, 4
$q$, true) AS map_lookup_2p_365d;

-- 1b. 2-period UNION ALL (+0 day / +31 days -> date+int4) + map_each + lookup + count(DISTINCT member_id)
SELECT pg_temp.smm_check($q$
WITH scoped AS NOT MATERIALIZED (
    SELECT
        f.id, f.member_id, f.dim1, f.metrics,
        'current'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('0 day' AS interval)) AS date) AS bucket_date
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
    UNION ALL
    SELECT
        f.id, f.member_id, f.dim1, f.metrics,
        'previous'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('31 days' AS interval)) AS date) AS bucket_date
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-10-01' AND f.dt <= DATE '2025-10-31'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
)
SELECT
    s.bucket_period,
    s.bucket_date,
    coalesce(mm.grp, r.key) AS grp,
    mm.sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT s.member_id) AS mem_cnt
FROM scoped s
CROSS JOIN LATERAL jsonb_each(s.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = s.dim1 AND mm.k = r.key
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2, 3, 4
$q$, true) AS map_lookup_2p_31d;

-- 1c. 2-period UNION ALL (+0 day / +1 year) + map_each + lookup + count(DISTINCT member_id)
SELECT pg_temp.smm_check($q$
WITH scoped AS NOT MATERIALIZED (
    SELECT
        f.id, f.member_id, f.dim1, f.metrics,
        'current'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('0 day' AS interval)) AS date) AS bucket_date
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-10-01' AND f.dt <= DATE '2025-11-30'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
    UNION ALL
    SELECT
        f.id, f.member_id, f.dim1, f.metrics,
        'previous'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('1 year' AS interval)) AS date) AS bucket_date
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2024-10-01' AND f.dt <= DATE '2024-11-30'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
)
SELECT
    s.bucket_period,
    s.bucket_date,
    coalesce(mm.grp, r.key) AS grp,
    mm.sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT s.member_id) AS mem_cnt
FROM scoped s
CROSS JOIN LATERAL jsonb_each(s.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = s.dim1 AND mm.k = r.key
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2, 3, 4
$q$, true) AS map_lookup_2p_year;

-- 1d. 2-period UNION ALL (+0 day / +1 month) + map_each + lookup + count(DISTINCT member_id)
SELECT pg_temp.smm_check($q$
WITH scoped AS NOT MATERIALIZED (
    SELECT
        f.id, f.member_id, f.dim1, f.metrics,
        'current'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('0 day' AS interval)) AS date) AS bucket_date
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
    UNION ALL
    SELECT
        f.id, f.member_id, f.dim1, f.metrics,
        'previous'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('1 month' AS interval)) AS date) AS bucket_date
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-10-01' AND f.dt <= DATE '2025-10-31'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
)
SELECT
    s.bucket_period,
    s.bucket_date,
    coalesce(mm.grp, r.key) AS grp,
    mm.sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT s.member_id) AS mem_cnt
FROM scoped s
CROSS JOIN LATERAL jsonb_each(s.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = s.dim1 AND mm.k = r.key
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2, 3, 4
$q$, true) AS map_lookup_2p_month;

-- 2a. Filtered MATERIALIZED member CTE + 2-period UNION ALL (+0 day / +365 days) + map_each + lookup + count(DISTINCT member_id)
SELECT pg_temp.smm_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
),
scoped AS NOT MATERIALIZED (
    SELECT
        f.id, f.member_id, f.dim1, f.metrics,
        'current'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('0 day' AS interval)) AS date) AS bucket_date
    FROM facts f
    JOIN target_members tm ON tm.id = f.member_id
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-10-01' AND f.dt <= DATE '2025-11-30'
    UNION ALL
    SELECT
        f.id, f.member_id, f.dim1, f.metrics,
        'previous'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('365 days' AS interval)) AS date) AS bucket_date
    FROM facts f
    JOIN target_members tm ON tm.id = f.member_id
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2024-10-01' AND f.dt <= DATE '2024-11-30'
)
SELECT
    s.bucket_period,
    s.bucket_date,
    coalesce(mm.grp, r.key) AS grp,
    mm.sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT s.member_id) AS mem_cnt
FROM scoped s
CROSS JOIN LATERAL jsonb_each(s.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = s.dim1 AND mm.k = r.key
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2, 3, 4
$q$, true) AS map_lookup_mat_cte_2p_365d;

-- 2b. Filtered MATERIALIZED member CTE + 2-period UNION ALL (+0 day / +1 year) + map_each + lookup + count(DISTINCT member_id)
SELECT pg_temp.smm_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
),
scoped AS NOT MATERIALIZED (
    SELECT
        f.id, f.member_id, f.dim1, f.metrics,
        'current'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('0 day' AS interval)) AS date) AS bucket_date
    FROM facts f
    JOIN target_members tm ON tm.id = f.member_id
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-10-01' AND f.dt <= DATE '2025-11-30'
    UNION ALL
    SELECT
        f.id, f.member_id, f.dim1, f.metrics,
        'previous'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('1 year' AS interval)) AS date) AS bucket_date
    FROM facts f
    JOIN target_members tm ON tm.id = f.member_id
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2024-10-01' AND f.dt <= DATE '2024-11-30'
)
SELECT
    s.bucket_period,
    s.bucket_date,
    coalesce(mm.grp, r.key) AS grp,
    mm.sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT s.member_id) AS mem_cnt
FROM scoped s
CROSS JOIN LATERAL jsonb_each(s.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = s.dim1 AND mm.k = r.key
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2, 3, 4
$q$, true) AS map_lookup_mat_cte_2p_year;

-- 3a. Scalar (non-map_each) 2-period UNION ALL (+0 day / +365 days -> date+int4)
SELECT pg_temp.smm_check($q$
WITH scoped AS NOT MATERIALIZED (
    SELECT
        f.id, f.member_id, f.val,
        'current'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('0 day' AS interval)) AS date) AS bucket_date
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-10-01' AND f.dt <= DATE '2025-11-30'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
    UNION ALL
    SELECT
        f.id, f.member_id, f.val,
        'previous'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('365 days' AS interval)) AS date) AS bucket_date
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2024-10-01' AND f.dt <= DATE '2024-11-30'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
)
SELECT
    s.bucket_period,
    s.bucket_date,
    round(avg(s.val)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT s.member_id) AS mem_cnt
FROM scoped s
GROUP BY 1, 2
ORDER BY 1, 2
$q$, true) AS scalar_2p_365d;

-- 3b. Scalar (non-map_each) 2-period UNION ALL (+0 day / +1 year)
SELECT pg_temp.smm_check($q$
WITH scoped AS NOT MATERIALIZED (
    SELECT
        f.id, f.member_id, f.val,
        'current'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('0 day' AS interval)) AS date) AS bucket_date
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-10-01' AND f.dt <= DATE '2025-11-30'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
    UNION ALL
    SELECT
        f.id, f.member_id, f.val,
        'previous'::text AS bucket_period,
        CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('1 year' AS interval)) AS date) AS bucket_date
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2024-10-01' AND f.dt <= DATE '2024-11-30'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
)
SELECT
    s.bucket_period,
    s.bucket_date,
    round(avg(s.val)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT s.member_id) AS mem_cnt
FROM scoped s
GROUP BY 1, 2
ORDER BY 1, 2
$q$, true) AS scalar_2p_year;

-- 3c. Direct date + int4, date - int4, and int4 + date on month bucket
SELECT pg_temp.smm_check($q$
SELECT
    CAST(date_trunc('month', f.dt) AS date) + 365 AS bucket_date,
    round(avg(f.val)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2024-10-01' AND f.dt <= DATE '2024-11-30'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
GROUP BY 1
ORDER BY 1
$q$, true) AS scalar_date_pli;

SELECT pg_temp.smm_check($q$
SELECT
    CAST(date_trunc('month', f.dt) AS date) - 30 AS bucket_date,
    round(avg(f.val)::numeric, 6) AS avg_val,
    count(*) AS cnt
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-10-01' AND f.dt <= DATE '2025-11-30'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
GROUP BY 1
ORDER BY 1
$q$, true) AS scalar_date_mii;

SELECT pg_temp.smm_check($q$
SELECT
    365 + CAST(date_trunc('month', f.dt) AS date) AS bucket_date,
    round(avg(f.val)::numeric, 6) AS avg_val,
    count(*) AS cnt
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2024-10-01' AND f.dt <= DATE '2024-11-30'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
GROUP BY 1
ORDER BY 1
$q$, true) AS scalar_int_pl_date;

DROP TABLE facts, metric_map, pairs, members;
DROP EXTENSION pg_sift;
