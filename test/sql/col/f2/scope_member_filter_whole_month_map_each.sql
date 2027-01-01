-- Regression test: whole-month vs partial-month 2-period map_each + LEFT JOIN
-- mapping lookup + filtered MATERIALIZED member CTE (strict subset of group)
-- served from Sift Scope Summary (Stored summary).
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

CREATE TABLE map_rules (
    dim_int int NOT NULL,
    raw_key text NOT NULL,
    grp_name text NOT NULL,
    sub_name text
);

CREATE TABLE facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    dt date NOT NULL,
    dim_int int NOT NULL,
    attr_a text NOT NULL,
    attr_b text NOT NULL,
    attr_c text NOT NULL,
    metrics jsonb NOT NULL,
    removed_at timestamp
);

-- 24 members in group 10, of which 4 match attr = 'X' (ids 1..4).
INSERT INTO members (id, attr)
SELECT g, CASE WHEN g <= 4 THEN 'X' WHEN g <= 12 THEN 'Y' ELSE 'Z' END
FROM generate_series(1, 24) g;

INSERT INTO pairs (member_id, group_id)
SELECT g, 10 FROM generate_series(1, 24) g;

INSERT INTO map_rules (dim_int, raw_key, grp_name, sub_name) VALUES
    (1, 'k1', 'G1', 'S1'),
    (1, 'k2', 'G2', NULL),
    (2, 'k1', 'G1', 'S2'),
    (2, 'k2', 'G2', NULL);

-- Rows across 2024-11, 2024-12, 2025-11, 2025-12 so both whole-month and
-- partial-month 2-period windows have non-empty data.
INSERT INTO facts (id, member_id, dt, dim_int, attr_a, attr_b, attr_c, metrics, removed_at)
SELECT
    g,
    1 + (g % 24),
    CASE
        WHEN g <= 1200 THEN DATE '2025-11-01' + (g % 30)
        WHEN g <= 1800 THEN DATE '2025-12-01' + (g % 31)
        WHEN g <= 3000 THEN DATE '2024-11-01' + (g % 30)
        ELSE DATE '2024-12-01' + (g % 31)
    END,
    1 + ((g / 2) % 2),
    'a' || (g % 3),
    'b' || (g % 4),
    'c' || (g % 2),
    jsonb_build_object(
        'k1', round((4.0 + (g % 60) / 10.0)::numeric, 1),
        'k2', round((5.0 + ((g * 3) % 50) / 10.0)::numeric, 1)
    ),
    CASE WHEN g % 30 = 0 THEN TIMESTAMP '2026-01-01 00:00:00' ELSE NULL END
FROM generate_series(1, 3600) g;

VACUUM (FREEZE, ANALYZE) members, pairs, map_rules, facts;

CREATE INDEX facts_col ON facts USING sift_col (
    id, member_id, dt, dim_int, attr_a, attr_b, attr_c, metrics, removed_at
) WITH (
    key_order = 'member_id, dt',
    paths = 'metrics.* float8',
    preagg = basic
);

CREATE INDEX facts_scope ON facts USING sift_scope (member_id, dt) WITH (
    base = facts_col,
    pairs = 'pairs(member_id, group_id) using pairs_group_member_idx',
    dims = 'dim_int, attr_a, attr_b, attr_c',
    measures = 'dim_int, metrics.*: [6.0, 8.0]'
) WHERE removed_at IS NULL;

ANALYZE members, pairs, map_rules, facts;

SELECT entity_month_raw_bytes > 0 AS has_entity_month
FROM sift.scope_section_sizes('facts_scope');

CREATE FUNCTION pg_temp.check_parity(q text)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    p jsonb;
    d1 int;
    d2 int;
    n_want int;
    n_got int;
    n_summary int;
    stored int;
    raw int;
BEGIN
    SET LOCAL sift.agg_scope = off;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE want_res AS ' || q;
    SELECT count(*) INTO n_want FROM want_res;

    SET LOCAL sift.agg_scope = on;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL random_page_cost = 0.01;
    SET LOCAL cpu_operator_cost = 0.00001;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got_res AS ' || q INTO j;
    SELECT count(*) INTO n_got FROM got_res;

    SELECT count(*) INTO d1 FROM (TABLE want_res EXCEPT ALL TABLE got_res) x;
    SELECT count(*) INTO d2 FROM (TABLE got_res EXCEPT ALL TABLE want_res) x;
    DROP TABLE want_res, got_res;

    p := j #> '{0,Plan}';
    n_summary := coalesce((SELECT count(*) FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")') x), 0);
    stored := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') x), 0);
    raw := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Sift"."Granules"."Scanned"') x), 0);

    IF d1 <> 0 OR d2 <> 0 THEN
        RETURN format('DIFF=%s/%s want=%s got=%s summary=%s stored=%s raw=%s', d1, d2, n_want, n_got, n_summary, stored, raw);
    END IF;
    IF n_want = 0 THEN
        RETURN 'EMPTY_WANT';
    END IF;
    IF n_summary = 0 OR stored = 0 OR raw > 0 THEN
        RETURN format('NO_STORED summary=%s stored=%s raw=%s', n_summary, stored, raw);
    END IF;
    RETURN 'ok';
END $$;

-- Case 1: Whole-month 2-period UNION ALL + filtered MATERIALIZED member CTE
-- + jsonb_each(metrics) + LEFT JOIN map_rules + count(distinct id/member_id) + FILTER
SELECT pg_temp.check_parity($q$
WITH target_members AS MATERIALIZED (
    SELECT m.id
    FROM members m
    WHERE m.id IN (SELECT member_id FROM pairs WHERE group_id IN (10))
      AND m.attr IN ('X')
),
all_dates AS (
    SELECT 'current'::text AS period
    UNION ALL
    SELECT 'previous'::text AS period
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim_int, f.metrics, 'current'::text AS period
    FROM facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
    UNION ALL
    SELECT f.id, f.member_id, f.dim_int, f.metrics, 'previous'::text AS period
    FROM facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2024-11-01' AND f.dt <= DATE '2024-11-30'
),
agg AS (
    SELECT
        sf.period,
        coalesce(mr.grp_name, r.key) AS grp,
        mr.sub_name AS sub,
        round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
        count(DISTINCT sf.id) AS fact_cnt,
        count(DISTINCT sf.member_id) AS mem_cnt,
        count(DISTINCT sf.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM scoped_facts sf
    CROSS JOIN LATERAL jsonb_each(sf.metrics) AS r(key, value)
    LEFT JOIN map_rules mr ON mr.dim_int = sf.dim_int AND mr.raw_key = r.key
    GROUP BY 1, 2, 3
)
SELECT ad.period, a.grp, a.sub, a.avg_val, a.fact_cnt, a.mem_cnt, a.hi_cnt
FROM all_dates ad
LEFT JOIN agg a ON a.period = ad.period
ORDER BY 1, 2, 3
$q$) AS case1_whole_month_2p;

-- Case 2: Partial-month 2-period control case
SELECT pg_temp.check_parity($q$
WITH target_members AS MATERIALIZED (
    SELECT m.id
    FROM members m
    WHERE m.id IN (SELECT member_id FROM pairs WHERE group_id IN (10))
      AND m.attr IN ('X')
),
all_dates AS (
    SELECT 'current'::text AS period
    UNION ALL
    SELECT 'previous'::text AS period
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim_int, f.metrics, 'current'::text AS period
    FROM facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2025-11-15' AND f.dt <= DATE '2025-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.dim_int, f.metrics, 'previous'::text AS period
    FROM facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2024-11-15' AND f.dt <= DATE '2024-12-15'
),
agg AS (
    SELECT
        sf.period,
        coalesce(mr.grp_name, r.key) AS grp,
        mr.sub_name AS sub,
        round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
        count(DISTINCT sf.id) AS fact_cnt,
        count(DISTINCT sf.member_id) AS mem_cnt,
        count(DISTINCT sf.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM scoped_facts sf
    CROSS JOIN LATERAL jsonb_each(sf.metrics) AS r(key, value)
    LEFT JOIN map_rules mr ON mr.dim_int = sf.dim_int AND mr.raw_key = r.key
    GROUP BY 1, 2, 3
)
SELECT ad.period, a.grp, a.sub, a.avg_val, a.fact_cnt, a.mem_cnt, a.hi_cnt
FROM all_dates ad
LEFT JOIN agg a ON a.period = ad.period
ORDER BY 1, 2, 3
$q$) AS case2_partial_month_2p;

-- Case 3a: Whole-month 2-period with duplicate member attr predicate
SELECT pg_temp.check_parity($q$
WITH target_members AS MATERIALIZED (
    SELECT m.id
    FROM members m
    WHERE m.id IN (SELECT member_id FROM pairs WHERE group_id IN (10))
      AND m.attr IN ('X')
      AND m.attr = 'X'
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim_int, f.metrics, 'current'::text AS period
    FROM facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
    UNION ALL
    SELECT f.id, f.member_id, f.dim_int, f.metrics, 'previous'::text AS period
    FROM facts f
    INNER JOIN target_members tm ON tm.id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.dt >= DATE '2024-11-01' AND f.dt <= DATE '2024-11-30'
)
SELECT
    sf.period,
    coalesce(mr.grp_name, r.key) AS grp,
    mr.sub_name AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(DISTINCT sf.id) AS fact_cnt,
    count(DISTINCT sf.member_id) AS mem_cnt,
    count(DISTINCT sf.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
FROM scoped_facts sf
CROSS JOIN LATERAL jsonb_each(sf.metrics) AS r(key, value)
LEFT JOIN map_rules mr ON mr.dim_int = sf.dim_int AND mr.raw_key = r.key
GROUP BY 1, 2, 3
ORDER BY 1, 2, 3
$q$) AS case3a_whole_month_2p_dup_pred;

-- Case 3b: Whole-month 1-period
SELECT pg_temp.check_parity($q$
WITH target_members AS MATERIALIZED (
    SELECT m.id
    FROM members m
    WHERE m.id IN (SELECT member_id FROM pairs WHERE group_id IN (10))
      AND m.attr IN ('X')
)
SELECT
    coalesce(mr.grp_name, r.key) AS grp,
    mr.sub_name AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(DISTINCT f.id) AS fact_cnt,
    count(DISTINCT f.member_id) AS mem_cnt,
    count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
FROM facts f
INNER JOIN target_members tm ON tm.id = f.member_id
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN map_rules mr ON mr.dim_int = f.dim_int AND mr.raw_key = r.key
WHERE f.removed_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1, 2
ORDER BY 1, 2
$q$) AS case3b_whole_month_1p;

-- Case 4: Open-low whole-month (dt <= '2025-11-30', must exclude 2025-12 rows)
SELECT pg_temp.check_parity($q$
WITH target_members AS MATERIALIZED (
    SELECT m.id
    FROM members m
    WHERE m.id IN (SELECT member_id FROM pairs WHERE group_id IN (10))
      AND m.attr IN ('X')
)
SELECT
    coalesce(mr.grp_name, r.key) AS grp,
    mr.sub_name AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(DISTINCT f.id) AS fact_cnt,
    count(DISTINCT f.member_id) AS mem_cnt,
    count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
FROM facts f
INNER JOIN target_members tm ON tm.id = f.member_id
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN map_rules mr ON mr.dim_int = f.dim_int AND mr.raw_key = r.key
WHERE f.removed_at IS NULL
  AND f.dt <= DATE '2025-11-30'
GROUP BY 1, 2
ORDER BY 1, 2
$q$) AS case4_open_low_whole_month;

DROP TABLE facts, map_rules, pairs, members;
DROP EXTENSION pg_sift;
