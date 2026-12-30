-- Post-outer-join lookup filter evaluation in Sift Scope Summary:
--   1. LEFT JOIN metric_map + WHERE COALESCE(mm.grp, r.key) = 'G0' (and split_part)
--      with avg, count(*), count(DISTINCT member_id) over 2 periods (both matched
--      and NULL-extended unmatched keys).
--   2. LEFT JOIN metric_map + WHERE mm.grp = 'G0' (effective inner match filter,
--      excluding unmatched keys).
--   3. LEFT JOIN metric_map + WHERE mm.grp IN ('G0', 'G1') with
--      GROUP BY COALESCE(mm.grp, r.key).
--   4. Post-OJ filter referencing only lookup columns (COALESCE(mm.grp, 'U') = 'U',
--      mm.grp IS NULL) and empty-result scalar aggregate parity.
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
    grp text,
    sub text
);
CREATE UNIQUE INDEX metric_map_pk ON metric_map (dim1, k);

CREATE TABLE facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    dt date NOT NULL,
    dim1 int NOT NULL,
    metrics jsonb NOT NULL,
    deleted_at timestamp
);

INSERT INTO members (id, attr)
SELECT g, CASE WHEN g % 2 = 0 THEN 'A' ELSE 'B' END
FROM generate_series(1, 60) g;

INSERT INTO pairs (member_id, group_id)
SELECT g, 1 FROM generate_series(1, 40) g
UNION ALL
SELECT g, 2 FROM generate_series(21, 60) g;

-- Map (dim1, k) -> grp:
--   k0 -> G0 for both dim1=1 and dim1=2
--   k1 -> G1 for dim1=1, G0 for dim1=2
--   k2 -> NULL grp for dim1=1 (matched row with NULL grp), G1 for dim1=2
--   G0, G0_sub, k_unmapped are intentionally absent from metric_map (unmatched OJ rows)
INSERT INTO metric_map (dim1, k, grp, sub) VALUES
    (1, 'k0', 'G0', 'S0'),
    (2, 'k0', 'G0', 'S0'),
    (1, 'k1', 'G1', 'S1'),
    (2, 'k1', 'G0', 'S2'),
    (1, 'k2', NULL, 'S3'),
    (2, 'k2', 'G1', 'S4');

-- 6,000 rows across 60 members x 2 calendar months (2025-11, 2024-11)
INSERT INTO facts (id, member_id, dt, dim1, metrics, deleted_at)
SELECT
    g,
    1 + (g % 60),
    CASE
        WHEN g <= 3000 THEN DATE '2025-11-01' + (g % 30)
        ELSE DATE '2024-11-01' + (g % 30)
    END,
    1 + ((g / 2) % 2),
    jsonb_build_object(
        'k0', round((4.0 + (g % 50) / 10.0)::numeric, 1),
        'k1', round((5.0 + ((g * 3) % 40) / 10.0)::numeric, 1),
        'k2', round((6.0 + ((g * 7) % 30) / 10.0)::numeric, 1),
        'G0', round((7.0 + ((g * 5) % 25) / 10.0)::numeric, 1),
        'G0_sub', round((3.5 + ((g * 11) % 45) / 10.0)::numeric, 1),
        'k_unmapped', round((2.0 + ((g * 13) % 60) / 10.0)::numeric, 1)
    ),
    CASE WHEN g % 30 = 0 THEN TIMESTAMP '2025-12-01 00:00:00' ELSE NULL END
FROM generate_series(1, 6000) g;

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

CREATE FUNCTION pg_temp.pojf_check(q text, expect_stored boolean)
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
    EXECUTE 'CREATE TEMP TABLE pojf_want AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE pojf_got AS ' || q INTO j;

    SELECT count(*) INTO d1 FROM (TABLE pojf_want EXCEPT ALL TABLE pojf_got) x;
    SELECT count(*) INTO d2 FROM (TABLE pojf_got EXCEPT ALL TABLE pojf_want) x;
    DROP TABLE pojf_want, pojf_got;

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
    RETURN 'ok';
END $$;

-- Case 1a: LEFT JOIN metric_map + WHERE COALESCE(mm.grp, r.key) = 'G0' over 2 periods
SELECT pg_temp.pojf_check($q$
SELECT
    p.slot,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN pairs pa ON pa.member_id = f.member_id
JOIN (VALUES ('p0', DATE '2025-11-01', DATE '2025-11-30'),
             ('p1', DATE '2024-11-01', DATE '2024-11-30')) p(slot, s, e)
  ON f.dt >= p.s AND f.dt <= p.e
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.key
WHERE pa.group_id = 1
  AND f.deleted_at IS NULL
  AND coalesce(mm.grp, r.key) = 'G0'
GROUP BY 1
ORDER BY 1
$q$, true) AS case1_coalesce_2p;

-- Case 1b: LEFT JOIN metric_map + WHERE COALESCE(mm.grp, split_part(r.key, '_', 1)) = 'G0' over 2 periods
SELECT pg_temp.pojf_check($q$
SELECT
    p.slot,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN pairs pa ON pa.member_id = f.member_id
JOIN (VALUES ('p0', DATE '2025-11-01', DATE '2025-11-30'),
             ('p1', DATE '2024-11-01', DATE '2024-11-30')) p(slot, s, e)
  ON f.dt >= p.s AND f.dt <= p.e
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.key
WHERE pa.group_id = 1
  AND f.deleted_at IS NULL
  AND coalesce(mm.grp, split_part(r.key, '_', 1)) = 'G0'
GROUP BY 1
ORDER BY 1
$q$, true) AS case1_coalesce_split_2p;

-- Case 2: LEFT JOIN metric_map + WHERE mm.grp = 'G0' (excludes unmatched keys)
SELECT pg_temp.pojf_check($q$
SELECT
    p.slot,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN pairs pa ON pa.member_id = f.member_id
JOIN (VALUES ('p0', DATE '2025-11-01', DATE '2025-11-30'),
             ('p1', DATE '2024-11-01', DATE '2024-11-30')) p(slot, s, e)
  ON f.dt >= p.s AND f.dt <= p.e
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.key
WHERE pa.group_id = 1
  AND f.deleted_at IS NULL
  AND mm.grp = 'G0'
GROUP BY 1
ORDER BY 1
$q$, true) AS case2_strict_eq;

-- Case 3: LEFT JOIN metric_map + WHERE mm.grp IN ('G0', 'G1') with GROUP BY COALESCE(mm.grp, r.key)
SELECT pg_temp.pojf_check($q$
SELECT
    p.slot,
    coalesce(mm.grp, r.key) AS grp_key,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN pairs pa ON pa.member_id = f.member_id
JOIN (VALUES ('p0', DATE '2025-11-01', DATE '2025-11-30'),
             ('p1', DATE '2024-11-01', DATE '2024-11-30')) p(slot, s, e)
  ON f.dt >= p.s AND f.dt <= p.e
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.key
WHERE pa.group_id = 1
  AND f.deleted_at IS NULL
  AND mm.grp IN ('G0', 'G1')
GROUP BY 1, 2
ORDER BY 1, 2
$q$, true) AS case3_in_grouped;

-- Case 4a: Post-OJ filter referencing only lookup column (mm.grp IS NULL: unmatched + NULL grp)
SELECT pg_temp.pojf_check($q$
SELECT
    coalesce(mm.grp, r.key) AS grp_key,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN pairs pa ON pa.member_id = f.member_id
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.key
WHERE pa.group_id = 1
  AND f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
  AND mm.grp IS NULL
GROUP BY 1
ORDER BY 1
$q$, true) AS case4_is_null;

-- Case 4b: Post-OJ filter matching 0 rows on scalar aggregate (emits single zero row)
SELECT pg_temp.pojf_check($q$
SELECT
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN pairs pa ON pa.member_id = f.member_id
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = r.key
WHERE pa.group_id = 1
  AND f.deleted_at IS NULL
  AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
  AND coalesce(mm.grp, r.key) = 'NO_SUCH_GROUP'
$q$, true) AS case4_empty_scalar;

DROP TABLE facts, metric_map, pairs, members;
DROP EXTENSION pg_sift;
