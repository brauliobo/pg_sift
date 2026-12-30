-- Member-attribute-filtered scope subsets via Sift Scope Summary
-- (entity_month / per-member cubes):
--   1. Scalar aggregates (avg, count(*), count(DISTINCT member_id)) over
--      MATERIALIZED and inlined member-filtered CTEs (calendar-month and
--      2-period rolling window).
--   2. jsonb_each(metrics) + LEFT JOIN metric_map + count(DISTINCT member_id)
--      over the filtered member CTE.
--   3. Filtered member CTE + GROUP BY members.cat.
--   4. Unmaintained INSERT/UPDATE/DELETE on facts and members (0/0 MVCC parity).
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

-- 80 members: group 1 has members 1..60, of which 20 have attr = 'A' (subset).
INSERT INTO members (id, attr, cat)
SELECT
    g,
    CASE WHEN g % 3 = 0 THEN 'A' WHEN g % 3 = 1 THEN 'B' ELSE 'C' END,
    'C' || (g % 4)
FROM generate_series(1, 80) g;

INSERT INTO pairs (member_id, group_id)
SELECT g, 1 FROM generate_series(1, 60) g
UNION ALL
SELECT g, 2 FROM generate_series(41, 80) g;

INSERT INTO metric_map (dim1, k, mapped_cat, mapped_sub) VALUES
    (1, 'k1', 'M1', 'S1'),
    (1, 'k2', 'M2', NULL),
    (2, 'k1', 'M1', 'S2'),
    (2, 'k2', 'M2', NULL);

-- 9,600 rows across 80 members x 3 months (2025-10, 2025-11, 2024-11)
INSERT INTO facts (id, member_id, dt, dim1, metrics, deleted_at)
SELECT
    g,
    1 + (g % 80),
    CASE
        WHEN g <= 3200 THEN DATE '2025-11-01' + (g % 30)
        WHEN g <= 6400 THEN DATE '2025-10-01' + (g % 31)
        ELSE DATE '2024-11-01' + (g % 30)
    END,
    1 + ((g / 2) % 2),
    jsonb_build_object(
        'k1', round((4.0 + (g % 60) / 10.0)::numeric, 1),
        'k2', round((5.0 + ((g * 3) % 50) / 10.0)::numeric, 1)
    ),
    CASE WHEN g % 25 = 0 THEN TIMESTAMP '2025-12-01 00:00:00' ELSE NULL END
FROM generate_series(1, 9600) g;

VACUUM (FREEZE, ANALYZE) members, pairs, metric_map, facts;

CREATE INDEX facts_col ON facts USING sift_col (
    id, member_id, dt, dim1, metrics, deleted_at
) WITH (
    key_order = 'member_id, dt',
    paths = 'metrics.* float8',
    preagg = basic
);

CREATE INDEX facts_preagg ON facts USING sift_preagg (
    member_id, dt, dim1
) WITH (
    base = facts_col,
    unnest = 'metrics.*',
    measures = 'avg(value), count(distinct id), count(distinct member_id), per_fact',
    granularity = granule
) WHERE deleted_at IS NULL;

CREATE INDEX facts_scope ON facts USING sift_scope (member_id, dt) WITH (
    base = facts_col,
    pairs = 'pairs(member_id, group_id) using pairs_group_member_idx',
    dims = 'dim1',
    measures = 'dim1, metrics.*: [6.0, 8.0]'
) WHERE deleted_at IS NULL;

ANALYZE members, pairs, metric_map, facts;

SELECT entity_month_raw_bytes > 0 AS has_entity_month
FROM sift.scope_section_sizes('facts_scope');

CREATE FUNCTION pg_temp.smfs_check(q text, expect_stored boolean)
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
    EXECUTE 'CREATE TEMP TABLE smfs_want AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE smfs_got AS ' || q INTO j;

    SELECT count(*) INTO d1 FROM (TABLE smfs_want EXCEPT ALL TABLE smfs_got) x;
    SELECT count(*) INTO d2 FROM (TABLE smfs_got EXCEPT ALL TABLE smfs_want) x;
    DROP TABLE smfs_want, smfs_got;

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

-- 1a. Scalar aggregate over MATERIALIZED filtered member CTE (calendar month)
SELECT pg_temp.smfs_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    round(avg((f.metrics->>'k1')::float8)::numeric, 6) AS avg_k1,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
$q$, true) AS scalar_mat_month;

-- 1b. Scalar aggregate over inlined filtered member join (calendar month)
SELECT pg_temp.smfs_check($q$
SELECT
    round(avg((f.metrics->>'k1')::float8)::numeric, 6) AS avg_k1,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN members m ON m.id = f.member_id
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
  AND m.id IN (SELECT member_id FROM pairs WHERE group_id = 1)
  AND m.attr = 'A'
$q$, true) AS scalar_inline_month;

-- 1c. Scalar aggregate over MATERIALIZED filtered member CTE (2-period rolling window)
SELECT pg_temp.smfs_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    p.slot,
    round(avg((f.metrics->>'k1')::float8)::numeric, 6) AS avg_k1,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
JOIN (VALUES ('p0', DATE '2025-11-01', DATE '2025-11-30'),
             ('p1', DATE '2024-11-01', DATE '2024-11-30')) p(slot, s, e)
  ON f.dt >= p.s AND f.dt <= p.e
WHERE f.deleted_at IS NULL
GROUP BY 1
ORDER BY 1
$q$, true) AS scalar_mat_2p;

-- 1d. Scalar aggregate over inlined filtered member join (2-period rolling window)
SELECT pg_temp.smfs_check($q$
SELECT
    p.slot,
    round(avg((f.metrics->>'k1')::float8)::numeric, 6) AS avg_k1,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN members m ON m.id = f.member_id
JOIN (VALUES ('p0', DATE '2025-11-01', DATE '2025-11-30'),
             ('p1', DATE '2024-11-01', DATE '2024-11-30')) p(slot, s, e)
  ON f.dt >= p.s AND f.dt <= p.e
WHERE f.deleted_at IS NULL
  AND m.id IN (SELECT member_id FROM pairs WHERE group_id = 1)
  AND m.attr = 'A'
GROUP BY 1
ORDER BY 1
$q$, true) AS scalar_inline_2p;

-- 2a. jsonb_each(metrics) + LEFT JOIN metric_map + count(DISTINCT member_id) over MATERIALIZED CTE
SELECT pg_temp.smfs_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    coalesce(mm.mapped_cat, r.key) AS cat,
    mm.mapped_sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.key
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1, 2
ORDER BY 1, 2
$q$, true) AS map_lookup_mat;

-- 2b. jsonb_each(metrics) + LEFT JOIN metric_map + count(DISTINCT member_id) over inlined join
SELECT pg_temp.smfs_check($q$
SELECT
    coalesce(mm.mapped_cat, r.key) AS cat,
    mm.mapped_sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN members m ON m.id = f.member_id
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.key
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
  AND m.id IN (SELECT member_id FROM pairs WHERE group_id = 1)
  AND m.attr = 'A'
GROUP BY 1, 2
ORDER BY 1, 2
$q$, true) AS map_lookup_inline;

-- 3a. Filtered MATERIALIZED member CTE + GROUP BY members.cat
SELECT pg_temp.smfs_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    tm.cat,
    round(avg((f.metrics->>'k1')::float8)::numeric, 6) AS avg_k1,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1
ORDER BY 1
$q$, true) AS group_cat_mat;

-- 3b. Filtered inlined member join + GROUP BY members.cat
SELECT pg_temp.smfs_check($q$
SELECT
    m.cat,
    round(avg((f.metrics->>'k1')::float8)::numeric, 6) AS avg_k1,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN members m ON m.id = f.member_id
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
  AND m.id IN (SELECT member_id FROM pairs WHERE group_id = 1)
  AND m.attr = 'A'
GROUP BY 1
ORDER BY 1
$q$, true) AS group_cat_inline;

-- 3c. Multi-value IN filter on MATERIALIZED member CTE + 2-period multi-month window + GROUP BY cat
SELECT pg_temp.smfs_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr IN ('A', 'B')
)
SELECT
    p.slot,
    tm.cat,
    round(avg((f.metrics->>'k1')::float8)::numeric, 4) AS avg_k1,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
JOIN (VALUES ('p0', DATE '2025-10-01', DATE '2025-11-30'),
             ('p1', DATE '2024-11-01', DATE '2024-11-30')) p(slot, s, e)
  ON f.dt >= p.s AND f.dt <= p.e
WHERE f.deleted_at IS NULL
GROUP BY 1, 2
ORDER BY 1, 2
$q$, true) AS in_filter_2p_mat;

-- 3d. Empty surviving member subset (scalar zero row parity)
SELECT pg_temp.smfs_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'NONE'
)
SELECT
    round(avg((f.metrics->>'k1')::float8)::numeric, 6) AS avg_k1,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
$q$, true) AS empty_subset_mat;

-- 4. Unmaintained INSERT/UPDATE/DELETE on facts and members (exact 0/0 MVCC parity)
INSERT INTO facts (id, member_id, dt, dim1, metrics, deleted_at) VALUES
    (10001, 3, DATE '2025-11-15', 1, '{"k1": 9.5, "k2": 8.5}'::jsonb, NULL),
    (10002, 4, DATE '2025-11-15', 2, '{"k1": 2.5, "k2": 3.5}'::jsonb, NULL);
UPDATE facts SET deleted_at = TIMESTAMP '2025-12-02 00:00:00' WHERE id IN (3, 6, 9);
DELETE FROM facts WHERE id IN (12, 15);
UPDATE members SET attr = 'B' WHERE id = 3;
UPDATE members SET attr = 'A', cat = 'C9' WHERE id = 4;

SELECT pg_temp.smfs_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    tm.cat,
    round(avg((f.metrics->>'k1')::float8)::numeric, 6) AS avg_k1,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1
ORDER BY 1
$q$, true) AS mvcc_group_cat_mat;

SELECT pg_temp.smfs_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    coalesce(mm.mapped_cat, r.key) AS cat,
    mm.mapped_sub AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.key
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1, 2
ORDER BY 1, 2
$q$, true) AS mvcc_map_lookup_mat;

SELECT pg_temp.smfs_check($q$
SELECT
    round(avg((f.metrics->>'k1')::float8)::numeric, 6) AS avg_k1,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN members m ON m.id = f.member_id
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
  AND m.id IN (SELECT member_id FROM pairs WHERE group_id = 1)
  AND m.attr = 'A'
$q$, true) AS mvcc_scalar_inline;

DROP TABLE facts, metric_map, pairs, members;
DROP EXTENSION pg_sift;
