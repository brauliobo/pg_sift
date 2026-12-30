\set ECHO none
-- Regression test: 4-dim map-measure sift_scope with ~40 rows/(member, month)
-- must retain SEC_SCOPE_ENTITY_MONTH and SIFT_SMETA_EM_DAY_MASKS so
-- count(DISTINCT member_id) Sift Scope Summary queries serve from Stored summary
-- with exact 0/0 EXCEPT ALL parity.
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE pairs (
    member_id int NOT NULL,
    grp_id int NOT NULL,
    PRIMARY KEY (member_id, grp_id)
) WITH (autovacuum_enabled = false);

INSERT INTO pairs (member_id, grp_id)
SELECT m, 1 + ((m - 1) % 3) FROM generate_series(1, 30) m;

CREATE TABLE facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    event_date date NOT NULL,
    dim1 int NOT NULL,
    dim2 int NOT NULL,
    dim3 text NOT NULL,
    dim4 text NOT NULL,
    metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

-- 3,600 rows across 30 members x 3 months = 90 (member, month) slots (40 rows/slot).
INSERT INTO facts (id, member_id, event_date, dim1, dim2, dim3, dim4, metrics)
SELECT
    g,
    1 + ((g - 1) % 30),
    (DATE '2025-01-01'
        + ((((g - 1) / 30) % 3) || ' months')::interval
        + ((((g - 1) / 90) % 28) || ' days')::interval)::date,
    1 + (g % 4),
    10 + (g % 5),
    'd3_' || (g % 3),
    'd4_' || (g % 6),
    jsonb_build_object(
        'm0', round((4.0 + (g % 60) / 10.0)::numeric, 1),
        'm1', round((5.0 + ((g * 3) % 50) / 10.0)::numeric, 1)
    )
FROM generate_series(1, 3600) g;

VACUUM (FREEZE, ANALYZE) pairs, facts;

CREATE INDEX facts_base ON facts USING sift_col (
    id, member_id, event_date, dim1, dim2, dim3, dim4, metrics
) WITH (
    key_order = 'member_id, event_date',
    paths = 'metrics.* float8',
    preagg = basic
);

CREATE INDEX facts_scope ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_base,
    pairs = 'pairs(member_id, grp_id)',
    dims = 'dim1, dim2, dim3, dim4',
    measures = 'dim1, dim2, metrics.*: [6.0, 8.0]'
);

ANALYZE pairs, facts;

-- Assert SEC_SCOPE_ENTITY_MONTH is retained on the 4-dim map-measure scope.
SELECT
    'em_section',
    entity_month_raw_bytes > 0 AS has_em_section
FROM sift.scope_section_sizes('facts_scope');

CREATE FUNCTION pg_temp.check_summary(label text, q text)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    p jsonb;
    d1 int;
    d2 int;
    uses_summary boolean;
    uses_stored boolean;
    raw_grans int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE want_res AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) CREATE TEMP TABLE got_res AS ' || q INTO j;

    SELECT count(*) INTO d1 FROM (TABLE want_res EXCEPT ALL TABLE got_res) x;
    SELECT count(*) INTO d2 FROM (TABLE got_res EXCEPT ALL TABLE want_res) x;
    DROP TABLE want_res, got_res;

    p := j #> '{0,Plan}';
    uses_summary := jsonb_path_exists(p, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")');
    uses_stored := jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored summary")');
    raw_grans := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Sift"."Granules"."Scanned"') x), 0);

    IF d1 <> 0 OR d2 <> 0 THEN
        RETURN format('%s: DIFF=%s/%s', label, d1, d2);
    END IF;
    IF NOT uses_summary OR NOT uses_stored OR raw_grans > 0 THEN
        RETURN format('%s: NO_STORED summary=%s stored=%s raw=%s', label, uses_summary, uses_stored, raw_grans);
    END IF;
    RETURN label || ': ok (0/0)';
END $$;

-- 1. By-member aggregation over whole-month window (requires SEC_SCOPE_ENTITY_MONTH)
SELECT pg_temp.check_summary('by_member_whole_month', $q$
SELECT
    f.member_id,
    count(*) AS n_rows,
    sum(f.dim1) AS sum_d1
FROM facts f
WHERE f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-02-28'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE grp_id = 1)
GROUP BY f.member_id
ORDER BY f.member_id
$q$);

-- 2. Map-each jsonb_each + count(DISTINCT member_id) over whole-month window (requires SEC_SCOPE_ENTITY_MONTH)
SELECT pg_temp.check_summary('map_each_distinct_member_whole_month', $q$
SELECT
    r.key,
    count(*) AS n_rows,
    count(DISTINCT f.member_id) AS n_members,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
WHERE f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-02-28'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE grp_id = 1)
GROUP BY r.key
ORDER BY r.key
$q$);

-- 3. Map-each jsonb_each + count(DISTINCT member_id) over partial-month window (requires SIFT_SMETA_EM_DAY_MASKS)
SELECT pg_temp.check_summary('map_each_distinct_member_day_mask', $q$
SELECT
    r.key,
    count(*) AS n_rows,
    count(DISTINCT f.member_id) AS n_members,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
WHERE f.event_date >= DATE '2025-01-05' AND f.event_date <= DATE '2025-02-20'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE grp_id = 1)
GROUP BY r.key
ORDER BY r.key
$q$);

DROP TABLE facts, pairs;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
