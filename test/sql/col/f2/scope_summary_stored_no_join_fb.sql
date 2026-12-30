-- Scope Summary Wave 9B:
--   1. 1-to-many member-keyed lookup (LEFT JOIN LATERAL unnest(members.tags))
--      with multiple tags per member, empty/NULL arrays, NULL array elements,
--      partial-month 2-period YoY, jsonb_each(metrics) + LEFT JOIN metric_map,
--      count(DISTINCT id), count(DISTINCT member_id), and bin FILTERs.
--   2. Filtered member subset (panel-style MATERIALIZED CTE) + multi-tag unnest.
--   3. Whole-month calendar 2-period YoY map_each + lookup + distinct parity.
--   4. Duplicate tag element ARRAY['dup', 'dup']:
--      - WITH count(DISTINCT id): safe bucket-collision fallback, exact parity.
--      - WITHOUT count(DISTINCT id): Stored summary exact parity (count(*)
--        multiplied, count(DISTINCT member_id) deduplicated).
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
    tags text[]
);

CREATE TABLE pairs (
    member_id int NOT NULL,
    group_id int NOT NULL
);
CREATE UNIQUE INDEX pairs_group_member_idx ON pairs (group_id, member_id);

CREATE TABLE metric_map (
    dim1 int NOT NULL,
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

INSERT INTO members (id, attr, tags)
SELECT
    g,
    CASE WHEN g % 2 = 0 THEN 'A' ELSE 'B' END,
    CASE
        WHEN g <= 60 THEN
            CASE g % 6
                WHEN 0 THEN NULL
                WHEN 1 THEN ARRAY[]::text[]
                WHEN 2 THEN ARRAY['t1']
                WHEN 3 THEN ARRAY['t1', 't2']
                WHEN 4 THEN ARRAY['t1', 't2', 't3']
                ELSE ARRAY['t2', NULL]
            END
        ELSE ARRAY['dup', 'dup']
    END
FROM generate_series(1, 70) g;

INSERT INTO pairs (member_id, group_id)
SELECT g, 1 FROM generate_series(1, 60) g
UNION ALL
SELECT g, 2 FROM generate_series(61, 70) g;

INSERT INTO metric_map (dim1, k, mapped_cat, mapped_sub) VALUES
    (1, 'k1', 'M1', 'S1'),
    (1, 'k2', 'M2', NULL),
    (2, 'k1', 'M1', 'S2'),
    (2, 'k2', 'M2', NULL);

INSERT INTO facts (id, member_id, dt, dim1, metrics, deleted_at)
SELECT
    g,
    1 + (g % 70),
    CASE
        WHEN g <= 2800 THEN DATE '2025-11-01' + (g % 45)
        ELSE DATE '2024-11-01' + (g % 45)
    END,
    1 + ((g / 2) % 2),
    jsonb_build_object(
        'k1', round((4.0 + (g % 60) / 10.0)::numeric, 1),
        'k2', round((5.0 + ((g * 3) % 50) / 10.0)::numeric, 1)
    ),
    CASE WHEN g % 25 = 0 THEN TIMESTAMP '2025-12-20 00:00:00' ELSE NULL END
FROM generate_series(1, 5600) g;

VACUUM (FREEZE, ANALYZE) members, pairs, metric_map, facts;

CREATE INDEX facts_col ON facts USING sift_col (id, member_id, dt, dim1, metrics, deleted_at)
    WITH (key_order = 'member_id, dt', paths = 'metrics.* float8', preagg = 'basic');

CREATE INDEX facts_scope_grp ON facts USING sift_scope (member_id, dt)
    WITH (
        base = 'facts_col',
        pairs = 'pairs(member_id, group_id) using pairs_group_member_idx',
        dims = 'dim1',
        measures = 'metrics.*: [6.0, 8.0]'
    )
    WHERE deleted_at IS NULL;

CREATE FUNCTION check_scope_stored(q text, expect_stored boolean) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    p text;
    has_scope boolean;
    has_stored boolean;
    has_fb boolean;
    d1 int;
    d2 int;
BEGIN
    SET LOCAL sift.agg_scope = on;
    CREATE TEMP TABLE IF NOT EXISTS _plan_lines (ord serial, line text) ON COMMIT DROP;
    TRUNCATE _plan_lines;
    FOR p IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
        INSERT INTO _plan_lines(line) VALUES (p);
    END LOOP;
    SELECT string_agg(line, E'\n' ORDER BY ord) INTO p FROM _plan_lines;

    has_scope := p LIKE '%Sift Scope Summary%';
    has_stored := p LIKE '%Scope Source: Stored summary%';
    has_fb := p LIKE '%Scope Fallback:%';

    IF NOT has_scope THEN
        RETURN 'NO_SCOPE_PLAN';
    END IF;
    IF expect_stored AND (NOT has_stored OR has_fb) THEN
        RETURN 'EXPECTED_STORED_GOT_FALLBACK';
    END IF;
    IF NOT expect_stored AND has_stored THEN
        RETURN 'EXPECTED_FALLBACK_GOT_STORED';
    END IF;

    EXECUTE 'CREATE TEMP TABLE _on ON COMMIT DROP AS ' || q;
    SET LOCAL sift.agg_scope = off;
    EXECUTE 'CREATE TEMP TABLE _off ON COMMIT DROP AS ' || q;
    SET LOCAL sift.agg_scope = on;

    SELECT count(*) INTO d1 FROM (SELECT * FROM _on EXCEPT ALL SELECT * FROM _off) s;
    SELECT count(*) INTO d2 FROM (SELECT * FROM _off EXCEPT ALL SELECT * FROM _on) s;
    DROP TABLE _on, _off;

    IF d1 <> 0 OR d2 <> 0 THEN
        RETURN format('DIFF on_minus_off=%s off_minus_on=%s', d1, d2);
    END IF;
    RETURN 'ok';
END;
$$;

-- 1. Group-style multi-tag lateral unnest, partial-month 2-period YoY
SELECT check_scope_stored($q$
WITH m AS MATERIALIZED (
    SELECT members.*
    FROM members
    WHERE members.id IN (SELECT member_id FROM pairs WHERE group_id IN (1))
      AND members.attr IN ('A', 'B')
),
f AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'current'::text AS period,
           CASE WHEN t.tag IS NULL THEN NULL ELSE jsonb_build_object('tag', t.tag) END AS dim
    FROM facts f
    INNER JOIN m ON m.id = f.member_id
    LEFT JOIN LATERAL unnest(m.tags) AS t(tag) ON true
    WHERE f.deleted_at IS NULL AND f.dt >= '2025-11-15' AND f.dt <= '2025-12-14'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'prev'::text AS period,
           CASE WHEN t.tag IS NULL THEN NULL ELSE jsonb_build_object('tag', t.tag) END AS dim
    FROM facts f
    INNER JOIN m ON m.id = f.member_id
    LEFT JOIN LATERAL unnest(m.tags) AS t(tag) ON true
    WHERE f.deleted_at IS NULL AND f.dt >= '2024-11-15' AND f.dt <= '2024-12-14'
)
SELECT coalesce(mm.mapped_cat, r.k) AS cat,
       mm.mapped_sub AS sub,
       f.period,
       f.dim,
       round(avg((r.v #>> '{}')::float8)::numeric, 6) AS mean,
       count(DISTINCT f.id) AS fact_cnt,
       count(DISTINCT f.member_id) AS mem_cnt,
       count(DISTINCT f.id) FILTER (WHERE (r.v #>> '{}')::float8 >= 8.0) AS hi_cnt,
       count(DISTINCT f.id) FILTER (WHERE (r.v #>> '{}')::float8 < 6.0) AS lo_cnt
FROM f
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(k, v)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.k
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2 NULLS FIRST, 3, 4 NULLS FIRST
$q$, true) AS group_multitag_partial;

-- 2. Panel-style filtered member subset + multi-tag lateral unnest
SELECT check_scope_stored($q$
WITH m AS MATERIALIZED (
    SELECT members.*
    FROM members
    WHERE members.id IN (SELECT member_id FROM pairs WHERE group_id IN (1))
      AND members.attr IN ('A')
),
f AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'current'::text AS period,
           CASE WHEN t.tag IS NULL THEN NULL ELSE jsonb_build_object('tag', t.tag) END AS dim
    FROM facts f
    INNER JOIN m ON m.id = f.member_id
    LEFT JOIN LATERAL unnest(m.tags) AS t(tag) ON true
    WHERE f.deleted_at IS NULL AND f.dt >= '2025-11-15' AND f.dt <= '2025-12-14'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'prev'::text AS period,
           CASE WHEN t.tag IS NULL THEN NULL ELSE jsonb_build_object('tag', t.tag) END AS dim
    FROM facts f
    INNER JOIN m ON m.id = f.member_id
    LEFT JOIN LATERAL unnest(m.tags) AS t(tag) ON true
    WHERE f.deleted_at IS NULL AND f.dt >= '2024-11-15' AND f.dt <= '2024-12-14'
)
SELECT coalesce(mm.mapped_cat, r.k) AS cat,
       mm.mapped_sub AS sub,
       f.period,
       f.dim,
       round(avg((r.v #>> '{}')::float8)::numeric, 6) AS mean,
       count(DISTINCT f.id) AS fact_cnt,
       count(DISTINCT f.member_id) AS mem_cnt
FROM f
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(k, v)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.k
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2 NULLS FIRST, 3, 4 NULLS FIRST
$q$, true) AS panel_multitag_partial;

-- 3. Whole-month calendar 2-period YoY + map_each + lookup + distinct
SELECT check_scope_stored($q$
WITH f AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'current'::text AS period
    FROM facts f
    WHERE f.deleted_at IS NULL AND f.dt >= '2025-11-01' AND f.dt <= '2025-11-30'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id IN (1))
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'prev'::text AS period
    FROM facts f
    WHERE f.deleted_at IS NULL AND f.dt >= '2024-11-01' AND f.dt <= '2024-11-30'
      AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id IN (1))
)
SELECT coalesce(mm.mapped_cat, r.k) AS cat,
       mm.mapped_sub AS sub,
       f.period,
       round(avg((r.v #>> '{}')::float8)::numeric, 6) AS mean,
       count(DISTINCT f.id) AS fact_cnt,
       count(DISTINCT f.member_id) AS mem_cnt
FROM f
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(k, v)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.k
GROUP BY 1, 2, 3
ORDER BY 1, 2 NULLS FIRST, 3
$q$, true) AS group_total_cal;

-- 4a. Duplicate tag element ARRAY['dup', 'dup'] WITH count(DISTINCT id): safe fallback + exact parity
SELECT check_scope_stored($q$
WITH m AS MATERIALIZED (
    SELECT members.*
    FROM members
    WHERE members.id IN (SELECT member_id FROM pairs WHERE group_id IN (2))
      AND members.attr IN ('A', 'B')
),
f AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'current'::text AS period,
           CASE WHEN t.tag IS NULL THEN NULL ELSE jsonb_build_object('tag', t.tag) END AS dim
    FROM facts f
    INNER JOIN m ON m.id = f.member_id
    LEFT JOIN LATERAL unnest(m.tags) AS t(tag) ON true
    WHERE f.deleted_at IS NULL AND f.dt >= '2025-11-15' AND f.dt <= '2025-12-14'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'prev'::text AS period,
           CASE WHEN t.tag IS NULL THEN NULL ELSE jsonb_build_object('tag', t.tag) END AS dim
    FROM facts f
    INNER JOIN m ON m.id = f.member_id
    LEFT JOIN LATERAL unnest(m.tags) AS t(tag) ON true
    WHERE f.deleted_at IS NULL AND f.dt >= '2024-11-15' AND f.dt <= '2024-12-14'
)
SELECT coalesce(mm.mapped_cat, r.k) AS cat,
       mm.mapped_sub AS sub,
       f.period,
       f.dim,
       count(DISTINCT f.id) AS fact_cnt,
       count(DISTINCT f.member_id) AS mem_cnt
FROM f
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(k, v)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.k
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2 NULLS FIRST, 3, 4 NULLS FIRST
$q$, false) AS dup_tag_distinct_id_safe_fb;

-- 4b. Duplicate tag element ARRAY['dup', 'dup'] WITHOUT count(DISTINCT id): Stored summary + exact parity
SELECT check_scope_stored($q$
WITH m AS MATERIALIZED (
    SELECT members.*
    FROM members
    WHERE members.id IN (SELECT member_id FROM pairs WHERE group_id IN (2))
      AND members.attr IN ('A', 'B')
),
f AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'current'::text AS period,
           CASE WHEN t.tag IS NULL THEN NULL ELSE jsonb_build_object('tag', t.tag) END AS dim
    FROM facts f
    INNER JOIN m ON m.id = f.member_id
    LEFT JOIN LATERAL unnest(m.tags) AS t(tag) ON true
    WHERE f.deleted_at IS NULL AND f.dt >= '2025-11-15' AND f.dt <= '2025-12-14'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics, 'prev'::text AS period,
           CASE WHEN t.tag IS NULL THEN NULL ELSE jsonb_build_object('tag', t.tag) END AS dim
    FROM facts f
    INNER JOIN m ON m.id = f.member_id
    LEFT JOIN LATERAL unnest(m.tags) AS t(tag) ON true
    WHERE f.deleted_at IS NULL AND f.dt >= '2024-11-15' AND f.dt <= '2024-12-14'
)
SELECT coalesce(mm.mapped_cat, r.k) AS cat,
       mm.mapped_sub AS sub,
       f.period,
       f.dim,
       count(*) AS row_cnt,
       round(avg((r.v #>> '{}')::float8)::numeric, 6) AS mean,
       count(DISTINCT f.member_id) AS mem_cnt
FROM f
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(k, v)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.k
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2 NULLS FIRST, 3, 4 NULLS FIRST
$q$, true) AS dup_tag_no_distinct_id_stored;

DROP FUNCTION check_scope_stored(text, boolean);
DROP TABLE facts, metric_map, pairs, members;
DROP EXTENSION pg_sift;
