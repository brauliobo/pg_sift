-- Scope Summary Wave 4C:
--   1. 2-hop member-table lookup (MATERIALIZED member CTE LEFT JOIN dim_a)
--      with CASE WHEN dim_a.label IS NULL THEN NULL ELSE jsonb_build_object('lbl', dim_a.label) END
--      both with jsonb_each(metrics) + LEFT JOIN metric_map + count(DISTINCT member_id)
--      and plain scalar aggregates.
--   2. GROUP BY CASE WHEN f.code IN (SELECT code FROM ref_codes) THEN jsonb_build_object('code', f.code) ELSE NULL END
--      on a scope dim (f.code).
--   3. GROUP BY CASE WHEN tm.code IN (SELECT code FROM ref_codes) THEN jsonb_build_object('code', tm.code) ELSE NULL END
--      on a MATERIALIZED member CTE column (tm.code).
\pset format unaligned
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE dim_a (
    id int PRIMARY KEY,
    label text
);

CREATE TABLE ref_codes (
    code text PRIMARY KEY
);

CREATE TABLE members (
    id int PRIMARY KEY,
    attr text NOT NULL,
    dim_a_id int,
    code text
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
    code text,
    metrics jsonb NOT NULL,
    deleted_at timestamp
);

INSERT INTO dim_a (id, label) VALUES
    (1, 'L1'),
    (2, 'L2'),
    (3, NULL);

INSERT INTO ref_codes (code) VALUES ('C1'), ('C2');

-- 80 members: group 1 has members 1..60, of which 30 have attr = 'A'.
-- Include NULL dim_a_id (g % 5 = 0), unmatched dim_a_id (99), NULL label (id=3),
-- and codes both inside ('C1', 'C2'), outside ('C3'), and NULL.
INSERT INTO members (id, attr, dim_a_id, code)
SELECT
    g,
    CASE WHEN g % 2 = 0 THEN 'A' ELSE 'B' END,
    CASE
        WHEN g % 5 = 0 THEN NULL
        WHEN g % 5 = 4 THEN 99
        ELSE 1 + (g % 3)
    END,
    CASE
        WHEN g % 4 = 0 THEN NULL
        WHEN g % 4 = 1 THEN 'C1'
        WHEN g % 4 = 2 THEN 'C2'
        ELSE 'C3'
    END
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

-- 6,400 rows across 80 members x 2 months (2025-11, 2024-11)
INSERT INTO facts (id, member_id, dt, dim1, code, metrics, deleted_at)
SELECT
    g,
    1 + (g % 80),
    CASE
        WHEN g <= 3200 THEN DATE '2025-11-01' + (g % 30)
        ELSE DATE '2024-11-01' + (g % 30)
    END,
    1 + ((g / 2) % 2),
    CASE
        WHEN g % 5 = 0 THEN NULL
        WHEN g % 5 = 1 THEN 'C1'
        WHEN g % 5 = 2 THEN 'C2'
        ELSE 'C3'
    END,
    jsonb_build_object(
        'k1', round((4.0 + (g % 60) / 10.0)::numeric, 1),
        'k2', round((5.0 + ((g * 3) % 50) / 10.0)::numeric, 1)
    ),
    CASE WHEN g % 25 = 0 THEN TIMESTAMP '2025-12-01 00:00:00' ELSE NULL END
FROM generate_series(1, 6400) g;

VACUUM (FREEZE, ANALYZE) dim_a, ref_codes, members, pairs, metric_map, facts;

CREATE INDEX facts_col ON facts USING sift_col (
    id, member_id, dt, dim1, code, metrics, deleted_at
) WITH (
    key_order = 'member_id, dt',
    paths = 'metrics.* float8',
    preagg = basic
);

CREATE INDEX facts_scope ON facts USING sift_scope (member_id, dt) WITH (
    base = facts_col,
    pairs = 'pairs(member_id, group_id) using pairs_group_member_idx',
    dims = 'dim1, code',
    measures = 'dim1, metrics.*: [6.0, 8.0]'
) WHERE deleted_at IS NULL;

ANALYZE dim_a, ref_codes, members, pairs, metric_map, facts;

SELECT entity_month_raw_bytes > 0 AS has_entity_month
FROM sift.scope_section_sizes('facts_scope');

CREATE FUNCTION pg_temp.w4c_check(q text, expect_stored boolean)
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
    EXECUTE 'CREATE TEMP TABLE w4c_want AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE w4c_got AS ' || q INTO j;

    SELECT count(*) INTO d1 FROM (TABLE w4c_want EXCEPT ALL TABLE w4c_got) x;
    SELECT count(*) INTO d2 FROM (TABLE w4c_got EXCEPT ALL TABLE w4c_want) x;
    DROP TABLE w4c_want, w4c_got;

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

-- Case 1a: 2-hop MATERIALIZED member CTE LEFT JOIN dim_a + jsonb_each + metric_map + count(DISTINCT member_id)
SELECT pg_temp.w4c_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    CASE WHEN d.label IS NULL THEN NULL ELSE jsonb_build_object('lbl', d.label) END AS dim_grp,
    coalesce(mm.mapped_cat, r.key) AS cat,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
LEFT JOIN dim_a d ON d.id = tm.dim_a_id
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.key
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1, 2
ORDER BY 1 NULLS LAST, 2
$q$, true) AS case1a_2hop_map_lookup;

-- Case 1b: 2-hop MATERIALIZED member CTE LEFT JOIN dim_a without jsonb_each
SELECT pg_temp.w4c_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    CASE WHEN d.label IS NULL THEN NULL ELSE jsonb_build_object('lbl', d.label) END AS dim_grp,
    round(avg((f.metrics->>'k1')::float8)::numeric, 6) AS avg_k1,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
LEFT JOIN dim_a d ON d.id = tm.dim_a_id
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1
ORDER BY 1 NULLS LAST
$q$, true) AS case1b_2hop_plain;

-- Case 1c: 2-hop MATERIALIZED member CTE LEFT JOIN dim_a with 2 periods
SELECT pg_temp.w4c_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    p.slot,
    CASE WHEN d.label IS NULL THEN NULL ELSE jsonb_build_object('lbl', d.label) END AS dim_grp,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
LEFT JOIN dim_a d ON d.id = tm.dim_a_id
JOIN (VALUES ('p0', DATE '2025-11-01', DATE '2025-11-30'),
             ('p1', DATE '2024-11-01', DATE '2024-11-30')) p(slot, s, e)
  ON f.dt >= p.s AND f.dt <= p.e
WHERE f.deleted_at IS NULL
GROUP BY 1, 2
ORDER BY 1, 2 NULLS LAST
$q$, true) AS case1c_2hop_2p;

-- Case 2a: GROUP BY CASE WHEN f.code IN (SELECT code FROM ref_codes) ... on scope dim (plain)
SELECT pg_temp.w4c_check($q$
SELECT
    CASE WHEN f.code IN (SELECT code FROM ref_codes) THEN jsonb_build_object('code', f.code) ELSE NULL END AS code_grp,
    round(avg((f.metrics->>'k1')::float8)::numeric, 6) AS avg_k1,
    count(*) AS cnt
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
GROUP BY 1
ORDER BY 1 NULLS LAST
$q$, true) AS case2a_fact_subplan_plain;

-- Case 2b: GROUP BY CASE WHEN f.code IN (SELECT code FROM ref_codes) ... with jsonb_each + metric_map + count(DISTINCT member_id)
SELECT pg_temp.w4c_check($q$
SELECT
    CASE WHEN f.code IN (SELECT code FROM ref_codes) THEN jsonb_build_object('code', f.code) ELSE NULL END AS code_grp,
    coalesce(mm.mapped_cat, r.key) AS cat,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.key
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)
GROUP BY 1, 2
ORDER BY 1 NULLS LAST, 2
$q$, true) AS case2b_fact_subplan_map;

-- Case 3a: GROUP BY CASE WHEN tm.code IN (SELECT code FROM ref_codes) ... on MATERIALIZED member CTE (plain)
SELECT pg_temp.w4c_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    CASE WHEN tm.code IN (SELECT code FROM ref_codes) THEN jsonb_build_object('code', tm.code) ELSE NULL END AS code_grp,
    round(avg((f.metrics->>'k1')::float8)::numeric, 6) AS avg_k1,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1
ORDER BY 1 NULLS LAST
$q$, true) AS case3a_member_subplan_plain;

-- Case 3b: GROUP BY CASE WHEN tm.code IN (SELECT code FROM ref_codes) ... with jsonb_each + metric_map + count(DISTINCT member_id)
SELECT pg_temp.w4c_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    CASE WHEN tm.code IN (SELECT code FROM ref_codes) THEN jsonb_build_object('code', tm.code) ELSE NULL END AS code_grp,
    coalesce(mm.mapped_cat, r.key) AS cat,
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
ORDER BY 1 NULLS LAST, 2
$q$, true) AS case3b_member_subplan_map;

-- Case 4a: Combined 2-hop LEFT JOIN dim_a + SubPlan on dim_a.label
INSERT INTO ref_codes (code) VALUES ('L1');
SELECT pg_temp.w4c_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    CASE WHEN d.label IN (SELECT code FROM ref_codes) THEN jsonb_build_object('lbl', d.label) ELSE NULL END AS dim_grp,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
LEFT JOIN dim_a d ON d.id = tm.dim_a_id
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1
ORDER BY 1 NULLS LAST
$q$, true) AS case4a_2hop_plus_subplan;

-- Case 4b: Unmaintained DML on dim_a, ref_codes, and facts (0/0 MVCC parity)
UPDATE dim_a SET label = 'L1_NEW' WHERE id = 1;
DELETE FROM ref_codes WHERE code = 'C2';
INSERT INTO ref_codes (code) VALUES ('C3');
INSERT INTO facts (id, member_id, dt, dim1, code, metrics, deleted_at)
VALUES (9999, 2, DATE '2025-11-15', 1, 'C3', '{"k1": 9.5, "k2": 7.5}'::jsonb, NULL);
DELETE FROM facts WHERE id = 10;

SELECT pg_temp.w4c_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    CASE WHEN d.label IS NULL THEN NULL ELSE jsonb_build_object('lbl', d.label) END AS dim_grp,
    coalesce(mm.mapped_cat, r.key) AS cat,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
LEFT JOIN dim_a d ON d.id = tm.dim_a_id
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.key
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1, 2
ORDER BY 1 NULLS LAST, 2
$q$, true) AS case4b_dml_2hop;

SELECT pg_temp.w4c_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    CASE WHEN tm.code IN (SELECT code FROM ref_codes) THEN jsonb_build_object('code', tm.code) ELSE NULL END AS code_grp,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1
ORDER BY 1 NULLS LAST
$q$, true) AS case4b_dml_member_subplan;

-- Case 4c: Safety decline: non-unique 2-hop table declines Sift Scope Summary cleanly
CREATE TABLE dim_a_nonuniq (id int, label text);
INSERT INTO dim_a_nonuniq VALUES (1, 'L1'), (1, 'L1_DUP'), (2, 'L2');
ANALYZE dim_a_nonuniq;
SELECT pg_temp.w4c_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    CASE WHEN d.label IS NULL THEN NULL ELSE jsonb_build_object('lbl', d.label) END AS dim_grp,
    count(*) AS cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
LEFT JOIN dim_a_nonuniq d ON d.id = tm.dim_a_id
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1
ORDER BY 1 NULLS LAST
$q$, false) AS case4c_nonuniq_2hop_decline;

DROP TABLE dim_a_nonuniq, facts, metric_map, pairs, members, ref_codes, dim_a;
DROP EXTENSION pg_sift;
