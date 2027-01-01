-- Synthetic entity_month dim/measure/dim_bins projection regression & perf gate:
-- 4-dim x 20-map-measure sift_scope index + 100 filtered members across 4 months.
-- Check parity and the chosen plan for a map lookup, a scalar, a non-first dimension and bins.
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
    mapped_cat text NOT NULL,
    mapped_sub text
);

CREATE TABLE facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    dt date NOT NULL,
    dim1 int NOT NULL,
    dim2 int NOT NULL,
    dim3 int NOT NULL,
    dim4 int NOT NULL,
    metrics jsonb NOT NULL,
    deleted_at timestamp
);

-- 150 members: group 1 has all 150, of which 100 have attr = 'A' (filtered subset).
INSERT INTO members (id, attr)
SELECT g, CASE WHEN g <= 100 THEN 'A' ELSE 'B' END
FROM generate_series(1, 150) g;

INSERT INTO pairs (member_id, group_id)
SELECT g, 1 FROM generate_series(1, 150) g;

INSERT INTO metric_map (dim1, k, mapped_cat, mapped_sub)
SELECT
    d,
    'k' || lpad(m::text, 2, '0'),
    'G' || ((m - 1) % 5),
    CASE WHEN m % 2 = 0 THEN 'S' || d ELSE NULL END
FROM generate_series(1, 4) d
CROSS JOIN generate_series(1, 20) m;

-- 12,000 rows across 150 members x 4 months (2025-08..2025-11), 4 dims, 20 map keys.
INSERT INTO facts (id, member_id, dt, dim1, dim2, dim3, dim4, metrics, deleted_at)
SELECT
    g,
    1 + ((g - 1) % 150),
    (DATE '2025-08-01' + ((((g - 1) / 150) % 4) || ' months')::interval)::date + ((g % 28)),
    1 + ((g / 3) % 4),
    1 + ((g / 5) % 12),
    1 + ((g / 7) % 20),
    1 + ((g / 11) % 30),
    jsonb_build_object(
        'k01', round((4.0 + ((g * 1) % 60) / 10.0)::numeric, 1),
        'k02', round((4.0 + ((g * 2) % 60) / 10.0)::numeric, 1),
        'k03', round((4.0 + ((g * 3) % 60) / 10.0)::numeric, 1),
        'k04', round((4.0 + ((g * 4) % 60) / 10.0)::numeric, 1),
        'k05', round((4.0 + ((g * 5) % 60) / 10.0)::numeric, 1),
        'k06', round((4.0 + ((g * 6) % 60) / 10.0)::numeric, 1),
        'k07', round((4.0 + ((g * 7) % 60) / 10.0)::numeric, 1),
        'k08', round((4.0 + ((g * 8) % 60) / 10.0)::numeric, 1),
        'k09', round((4.0 + ((g * 9) % 60) / 10.0)::numeric, 1),
        'k10', round((4.0 + ((g * 10) % 60) / 10.0)::numeric, 1),
        'k11', round((4.0 + ((g * 11) % 60) / 10.0)::numeric, 1),
        'k12', round((4.0 + ((g * 12) % 60) / 10.0)::numeric, 1),
        'k13', round((4.0 + ((g * 13) % 60) / 10.0)::numeric, 1),
        'k14', round((4.0 + ((g * 14) % 60) / 10.0)::numeric, 1),
        'k15', round((4.0 + ((g * 15) % 60) / 10.0)::numeric, 1),
        'k16', round((4.0 + ((g * 16) % 60) / 10.0)::numeric, 1),
        'k17', round((4.0 + ((g * 17) % 60) / 10.0)::numeric, 1),
        'k18', round((4.0 + ((g * 18) % 60) / 10.0)::numeric, 1),
        'k19', round((4.0 + ((g * 19) % 60) / 10.0)::numeric, 1),
        'k20', round((4.0 + ((g * 20) % 60) / 10.0)::numeric, 1)
    ),
    NULL
FROM generate_series(1, 12000) g;

VACUUM (FREEZE, ANALYZE) members, pairs, metric_map, facts;

CREATE INDEX facts_col ON facts USING sift_col (
    id, member_id, dt, dim1, dim2, dim3, dim4, metrics, deleted_at
) WITH (
    key_order = 'member_id, dt',
    paths = 'metrics.* float8',
    preagg = basic
);

CREATE INDEX facts_scope ON facts USING sift_scope (member_id, dt) WITH (
    base = facts_col,
    pairs = 'pairs(member_id, group_id) using pairs_group_member_idx',
    dims = 'dim1, dim2, dim3, dim4',
    measures = 'dim1, metrics.*: [6.0, 8.0]'
) WHERE deleted_at IS NULL;

ANALYZE members, pairs, metric_map, facts;

SELECT entity_month_raw_bytes > 0 AS has_entity_month
FROM sift.scope_section_sizes('facts_scope');

CREATE FUNCTION pg_temp.edp_check(q text)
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
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE edp_want AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE edp_got AS ' || q INTO j;

    SELECT count(*) INTO d1 FROM (TABLE edp_want EXCEPT ALL TABLE edp_got) x;
    SELECT count(*) INTO d2 FROM (TABLE edp_got EXCEPT ALL TABLE edp_want) x;
    DROP TABLE edp_want, edp_got;

    p := j #> '{0,Plan}';
    n_summary := coalesce((SELECT count(*) FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")') x), 0);
    stored := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') x), 0);
    raw := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Sift"."Granules"."Scanned"') x), 0);
    src := (SELECT x #>> '{}' FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")."Scope Source"') x LIMIT 1);

    IF d1 <> 0 OR d2 <> 0 THEN
        RETURN format('DIFF=%s/%s', d1, d2);
    END IF;
    IF n_summary = 0 AND stored = 0 AND raw > 0 AND
       jsonb_path_exists(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")') THEN
        RETURN 'raw aggregate';
    END IF;
    IF n_summary = 0 OR stored = 0 OR raw > 0 OR src IS DISTINCT FROM 'Stored summary' THEN
        RETURN format('BAD_PLAN summary=%s stored=%s raw=%s src=%s', n_summary, stored, raw, coalesce(src, 'NULL'));
    END IF;
    RETURN 'ok';
END $$;

-- 1. 1 of 4 dims (dim1) + jsonb_each(metrics) + LEFT JOIN metric_map + count(DISTINCT member_id)
SELECT pg_temp.edp_check($q$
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
  AND f.dt >= DATE '2025-08-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1, 2
ORDER BY 1, 2
$q$) AS dim1_map_lookup_distinct;

-- 2. 0 of 4 dims (scalar) + 1 of 20 measures + count(DISTINCT member_id)
SELECT pg_temp.edp_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    round(avg((f.metrics->>'k01')::float8)::numeric, 6) AS avg_k01,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-08-01' AND f.dt <= DATE '2025-11-30'
$q$) AS zero_dim_scalar;

-- 3. Non-first dim (dim3 of 4) + subset of measures (k05, k15)
SELECT pg_temp.edp_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    f.dim3,
    round(avg((f.metrics->>'k05')::float8)::numeric, 6) AS avg_k05,
    round(avg((f.metrics->>'k15')::float8)::numeric, 6) AS avg_k15,
    count(*) AS cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-08-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1
ORDER BY 1
$q$) AS nonfirst_dim3_meas_subset;

-- 4. Dim bins requested on dim2 (verifies need.dim_bins = true preserves parity)
SELECT pg_temp.edp_check($q$
WITH target_members AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM pairs WHERE group_id = 1)
      AND attr = 'A'
)
SELECT
    f.dim2,
    count(*) FILTER (WHERE (f.metrics->>'k01')::float8 >= 8.0) AS hi_k01,
    count(*) FILTER (WHERE (f.metrics->>'k01')::float8 <= 6.0) AS lo_k01,
    count(*) AS cnt
FROM facts f
JOIN target_members tm ON tm.id = f.member_id
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-08-01' AND f.dt <= DATE '2025-11-30'
GROUP BY 1
ORDER BY 1
$q$) AS dim2_bins;

DROP TABLE facts, metric_map, pairs, members;
DROP EXTENSION pg_sift;
