\set ECHO none
-- Regression test: 4-dim map-measure sift_scope built in parallel over a
-- 10-partition sift_col base with ~22.7 rows/(member, month) and members
-- spanning multiple partitions must retain SEC_SCOPE_ENTITY_MONTH and
-- SIFT_SMETA_EM_DAY_MASKS so jsonb_each + count(DISTINCT member_id) queries
-- serve from Stored summary with raw = 0 and exact 0/0 parity.
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET min_parallel_table_scan_size = 0;
SET maintenance_work_mem = '64MB';
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE pairs (
    member_id int NOT NULL,
    grp_id int NOT NULL,
    PRIMARY KEY (member_id, grp_id)
) WITH (autovacuum_enabled = false);

INSERT INTO pairs (member_id, grp_id)
SELECT m, 1 + ((m - 1) % 5) FROM generate_series(1, 250) m;

CREATE TABLE facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    event_date date NOT NULL,
    dim1 int NOT NULL,
    dim2 int NOT NULL,
    dim3 text NOT NULL,
    dim4 text NOT NULL,
    metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);

SET max_parallel_maintenance_workers = 0;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE INDEX facts_base ON facts USING sift_col (
    id, member_id, event_date, dim1, dim2, dim3, dim4, metrics
) WITH (
    key_order = 'id',
    paths = 'metrics.* float8',
    preagg = basic,
    track_changes = 'ctid'
);

-- Split into 10 distinct sift_col partitions (2,270 rows each = 22,700 rows).
SELECT 'split_10_parts', sift._test_f2_split_many('facts_base', 1, NULL, 9, 2270) = 9;

-- 22,700 rows across 250 members x 4 months = 1,000 unique (member, month)
-- slots (22.70 rows/slot). Each partition holds 30 members so 20% of members
-- span adjacent partitions (1,200 (part_id, member, month) entries).
INSERT INTO facts (id, member_id, event_date, dim1, dim2, dim3, dim4, metrics)
SELECT
    g,
    1 + ((((g - 1) / 2270) * 25 + ((g - 1) % 30)) % 250),
    (DATE '2025-01-01'
        + ((((g - 1) / 30) % 4) || ' months')::interval
        + ((((g - 1) / 120) % 22) || ' days')::interval)::date,
    1 + (g % 4),
    10 + (g % 5),
    'd3_' || (g % 3),
    'd4_' || (g % 6),
    jsonb_build_object(
        'm0', round((4.0 + (g % 60) / 10.0)::numeric, 1),
        'm1', round((5.0 + ((g * 3) % 50) / 10.0)::numeric, 1)
    )
FROM generate_series(1, 22700) g;

SELECT bool_and(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base')
WHERE has_slab \g /dev/null

ANALYZE pairs, facts;

SELECT 'multi_part_base', count(*) = 10
FROM sift._test_f2_partitions('facts_base');

-- Build 4-dim map-measure sift_scope in parallel across all 10 partitions.
SET max_parallel_maintenance_workers = 2;
SET sift.test_limits = 'f2_granule_rows=128,scope_build_mem_min=1048576';
SET sift.test_par_workers = 0;
CREATE INDEX facts_scope ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_base,
    pairs = 'pairs(member_id, grp_id)',
    dims = 'dim1, dim2, dim3, dim4',
    measures = 'dim1, dim2, metrics.*: [6.0, 8.0]'
);

SELECT 'par_workers', current_setting('sift.test_par_workers')::int > 0;

ANALYZE pairs, facts;

-- Assert SEC_SCOPE_ENTITY_MONTH is retained.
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

-- 1. Map-each jsonb_each + count(DISTINCT member_id) over whole-month window
SELECT pg_temp.check_summary('map_each_distinct_member_whole_month', $q$
SELECT
    r.key,
    count(*) AS n_rows,
    count(DISTINCT f.member_id) AS n_members,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
WHERE f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE grp_id = 1)
GROUP BY r.key
ORDER BY r.key
$q$);

-- 2. Map-each jsonb_each + count(DISTINCT member_id) over partial-month window
SELECT pg_temp.check_summary('map_each_distinct_member_day_mask', $q$
SELECT
    r.key,
    count(*) AS n_rows,
    count(DISTINCT f.member_id) AS n_members,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(*) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) AS r(key, value)
WHERE f.event_date >= DATE '2025-01-05' AND f.event_date <= DATE '2025-03-18'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE grp_id = 1)
GROUP BY r.key
ORDER BY r.key
$q$);

-- 3. Heavy cross-partition overlap (5x: every member in 5 partitions -> 5,000
-- (part_id, member, month) entries vs 1,000 unique slots at 22.70 rows/slot).
DROP INDEX facts_scope;
DROP TABLE facts;

CREATE TABLE facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    event_date date NOT NULL,
    dim1 int NOT NULL,
    dim2 int NOT NULL,
    dim3 text NOT NULL,
    dim4 text NOT NULL,
    metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);

SET max_parallel_maintenance_workers = 0;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE INDEX facts_base ON facts USING sift_col (
    id, member_id, event_date, dim1, dim2, dim3, dim4, metrics
) WITH (
    key_order = 'id',
    paths = 'metrics.* float8',
    preagg = basic,
    track_changes = 'ctid'
);
SELECT 'split_10_parts_heavy', sift._test_f2_split_many('facts_base', 1, NULL, 9, 2270) = 9;

INSERT INTO facts (id, member_id, event_date, dim1, dim2, dim3, dim4, metrics)
SELECT
    g,
    1 + ((((g - 1) / 2270) * 25 + ((g - 1) % 125)) % 250),
    (DATE '2025-01-01'
        + ((((g - 1) / 125) % 4) || ' months')::interval
        + ((((g - 1) / 500) % 22) || ' days')::interval)::date,
    1 + (g % 4),
    10 + (g % 5),
    'd3_' || (g % 3),
    'd4_' || (g % 6),
    jsonb_build_object(
        'm0', round((4.0 + (g % 60) / 10.0)::numeric, 1),
        'm1', round((5.0 + ((g * 3) % 50) / 10.0)::numeric, 1)
    )
FROM generate_series(1, 22700) g;

SELECT bool_and(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base')
WHERE has_slab \g /dev/null

ANALYZE pairs, facts;

SET max_parallel_maintenance_workers = 2;
SET sift.test_limits = 'f2_granule_rows=128,scope_build_mem_min=1048576';
CREATE INDEX facts_scope ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_base,
    pairs = 'pairs(member_id, grp_id)',
    dims = 'dim1, dim2, dim3, dim4',
    measures = 'dim1, dim2, metrics.*: [6.0, 8.0]'
);

SELECT
    'em_section_heavy',
    entity_month_raw_bytes > 0 AS has_em_section
FROM sift.scope_section_sizes('facts_scope');

-- Every member spans ten partitions in one month (90 rows/member).
-- Collapsing the partitions removes the part slots but keeps day masks.
DROP INDEX facts_scope;
CREATE TABLE dense (LIKE facts INCLUDING CONSTRAINTS) WITH (autovacuum_enabled = false);
DROP TABLE facts;
ALTER TABLE dense RENAME TO facts;
SET max_parallel_maintenance_workers = 0;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE INDEX facts_base ON facts USING sift_col (id, member_id, event_date, dim1, dim2, dim3, dim4, metrics)
WITH (key_order = 'id', paths = 'metrics.* float8', preagg = basic, track_changes = 'ctid');
SELECT 'split_dense', sift._test_f2_split_many('facts_base', 1, NULL, 9, 2250) = 9;
INSERT INTO facts
SELECT g, 1 + (g - 1) % 250, DATE '2025-01-01' + ((g - 1) / 250) % 28,
       g % 4, g % 5, 'd3_' || (g % 3), 'd4_' || (g % 6),
       CASE WHEN g % 3 = 0 THEN '{"m0":5,"m1":8}' ELSE '{"m0":4,"m2":6}' END::jsonb
FROM generate_series(1, 22500) g;
SELECT bool_and(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
ANALYZE facts;
CREATE INDEX facts_scope ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_base, pairs = 'pairs(member_id, grp_id)', dims = 'dim1, dim2, dim3, dim4',
    measures = 'dim1, dim2, metrics.*: [6.0, 8.0]'
);

SELECT sift.verify('facts_scope') \g /dev/null
SELECT pg_temp.check_summary('dense_month', $q$
SELECT r.key, count(*) AS n_rows, count(DISTINCT f.member_id) AS n_members
FROM facts f CROSS JOIN LATERAL jsonb_each(f.metrics) r
WHERE f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-02-01'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE grp_id = 1)
GROUP BY r.key
$q$);
SELECT pg_temp.check_summary('dense_days', $q$
SELECT r.key, count(*) AS n_rows, count(DISTINCT f.member_id) AS n_members
FROM facts f CROSS JOIN LATERAL jsonb_each(f.metrics) r
WHERE f.event_date >= DATE '2025-01-05' AND f.event_date < DATE '2025-01-18'
  AND f.member_id IN (SELECT member_id FROM pairs WHERE grp_id = 1)
GROUP BY r.key
$q$);

DROP TABLE facts, pairs;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
