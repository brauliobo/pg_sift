#!/usr/bin/env bash
# Format 2.4 Architecture Lane rc9-arch-family:
# Common Scope Composition - shared sift_preagg payload serving unscoped queries,
# Boolean membership scopes (IN / EXISTS), exact multiplicity join scopes, and
# set semantics for COUNT(DISTINCT) across scalar and map preagg payloads.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 10

node_init scp 1 "shared_preload_libraries = ''
autovacuum = off
sift.format_version = '2.4'
sift.test_create_format1 = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
jit = off
timezone = 'UTC'"
node_start scp || bail "start node scp"

sql scp <<'SQL' >/dev/null || bail "setup scope composition schema"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=256';

CREATE TABLE dim_pairs (
    scope_id  int4 NOT NULL,
    entity_id int4 NOT NULL,
    PRIMARY KEY (scope_id, entity_id)
) WITH (autovacuum_enabled = false);

INSERT INTO dim_pairs VALUES
    (1, 1), (1, 2), (1, 3),
    (2, 4), (2, 5),
    (3, 2), (3, 3), (3, 4);

CREATE TABLE facts (
    id         int4 PRIMARY KEY,
    entity_id  int4 NOT NULL,
    event_date date NOT NULL,
    amount     int4 NOT NULL,
    score      float8 NOT NULL,
    metrics    jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT g,
       (g % 8) + 1,
       DATE '2025-01-01' + ((g * 5) % 360),
       (g % 50) + 1,
       ((g % 20) + 1)::float8 * 0.5,
       jsonb_build_object(
           'm1', ((g % 5) + 1)::float8,
           'm2', (((g + 2) % 5) + 1)::float8
       )
FROM generate_series(1, 2048) g;

CREATE INDEX facts_col ON facts
    USING sift_col (id, entity_id, event_date, amount, score, metrics)
    WITH (
        key_order = 'entity_id, event_date',
        paths = 'metrics.* float8',
        preagg = 'off',
        track_changes = 'id'
    );

-- Single shared scalar preagg payload for BOTH scoped and unscoped queries
CREATE INDEX facts_pa_shared ON facts
    USING sift_preagg (entity_id, date_trunc('day', event_date::timestamp))
    WITH (
        base = 'facts_col',
        granularity = 'granule',
        measures = 'count(*), sum(amount), sum(score), min(amount), max(amount), count(DISTINCT id)'
    );

-- Single shared map preagg payload for BOTH scoped and unscoped map queries
CREATE INDEX facts_map_shared ON facts
    USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
    WITH (
        base = 'facts_col',
        unnest = 'metrics.*',
        granularity = 'granule',
        measures = 'avg(value), count(value), count(DISTINCT amount)'
    );

VACUUM (FREEZE, ANALYZE) dim_pairs, facts;

CREATE FUNCTION public.except_all_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    a text[];
    b text[];
    diffs bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO a;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO b;
    SELECT count(*) INTO diffs FROM (
        (SELECT x FROM unnest(a) x EXCEPT ALL SELECT x FROM unnest(b) x)
        UNION ALL
        (SELECT x FROM unnest(b) x EXCEPT ALL SELECT x FROM unnest(a) x)
    ) d;
    RETURN cardinality(b) > 0 AND diffs = 0;
END $$;

CREATE FUNCTION public.preagg_zero_raw(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
    preagg_grans int;
    raw_scanned int;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    EXECUTE format('EXPLAIN (ANALYZE, FORMAT JSON) %s', q) INTO plan;
    SELECT coalesce(max((v #>> '{}')::int), 0) INTO preagg_grans
    FROM (VALUES ('Answered From Stored Aggregates'), ('Pre-Aggregated Granules')) m(k)
    CROSS JOIN LATERAL jsonb_path_query(plan, format('$.**."%s"', m.k)::jsonpath) v;
    SELECT coalesce(max((v #>> '{}')::int), 0) INTO raw_scanned
    FROM jsonb_path_query(plan, '$.**."Scanned"') v;
    RETURN preagg_grans > 0 AND raw_scanned = 0;
END $$;
SQL

check "facts_pa_shared sift.check is 0" test "$(sql scp "SELECT count(*) FROM sift.check('facts_pa_shared')")" = "0"
check "facts_map_shared sift.check is 0" test "$(sql scp "SELECT count(*) FROM sift.check('facts_map_shared')")" = "0"

# 1. Unscoped scalar query on shared payload (also tests day -> month refinement)
q_unscoped="SELECT date_trunc('month', event_date::timestamp) AS mo, count(*), sum(amount), round(sum(score)::numeric, 4), min(amount), max(amount), count(DISTINCT id) FROM facts GROUP BY 1 ORDER BY 1"
check "unscoped scalar uses shared preagg with 0 raw" test "$(sql scp "SELECT public.preagg_zero_raw(\$\$${q_unscoped}\$\$)")" = "t"
check "unscoped scalar EXCEPT ALL parity" test "$(sql scp "SELECT public.except_all_parity(\$\$${q_unscoped}\$\$)")" = "t"

# 2. Boolean membership scope (IN / semi-join) on same shared payload
q_in="SELECT date_trunc('month', f.event_date::timestamp) AS mo, count(*), sum(f.amount), min(f.amount), max(f.amount), count(DISTINCT f.id) FROM facts f WHERE f.entity_id IN (SELECT p.entity_id FROM dim_pairs p WHERE p.scope_id IN (1, 3)) GROUP BY 1 ORDER BY 1"
check "Boolean membership IN scope parity" test "$(sql scp "SELECT public.except_all_parity(\$\$${q_in}\$\$)")" = "t"

# 3. Exact multiplicity join scope (entities 2 and 3 appear in both scope 1 and scope 3 -> weight = 2)
#    Additive count(*)/sum scale by multiplicity; min/max idempotent; count(DISTINCT id) uses set semantics!
q_mult="SELECT count(*), sum(f.amount), round(sum(f.score)::numeric, 4), min(f.amount), max(f.amount), count(DISTINCT f.id) FROM facts f JOIN dim_pairs p ON p.entity_id = f.entity_id WHERE p.scope_id IN (1, 3)"
check "multiplicity join scope parity (set semantics for distinct)" test "$(sql scp "SELECT public.except_all_parity(\$\$${q_mult}\$\$)")" = "t"

# 4. Single-scope join (unit weight = 1) on same shared payload
q_single="SELECT date_trunc('quarter', f.event_date::timestamp) AS qtr, count(*), sum(f.amount), count(DISTINCT f.id) FROM facts f JOIN dim_pairs p ON p.entity_id = f.entity_id WHERE p.scope_id = 1 GROUP BY 1 ORDER BY 1"
check "single-scope join with day->quarter refinement parity" test "$(sql scp "SELECT public.except_all_parity(\$\$${q_single}\$\$)")" = "t"

# 5. Unscoped map query on shared map payload
q_map_un="SELECT k, count(v::float8), round(avg(v::float8)::numeric, 4), count(DISTINCT f.amount) FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) AS e(k, v) GROUP BY k ORDER BY k"
check "unscoped map query zero raw + parity" test "$(sql scp "SELECT public.preagg_zero_raw(\$\$${q_map_un}\$\$) AND public.except_all_parity(\$\$${q_map_un}\$\$)")" = "t"

# 6. Scoped map query (multiplicity join) on same shared map payload
q_map_sc="SELECT k, count(v::float8), round(avg(v::float8)::numeric, 4), count(DISTINCT f.amount) FROM facts f JOIN dim_pairs p ON p.entity_id = f.entity_id CROSS JOIN LATERAL jsonb_each_text(f.metrics) AS e(k, v) WHERE p.scope_id IN (1, 3) GROUP BY k ORDER BY k"
check "scoped map multiplicity join parity" test "$(sql scp "SELECT public.except_all_parity(\$\$${q_map_sc}\$\$)")" = "t"

# 7. Final sift.check = 0
check "shared payloads sift.check = 0" test "$(sql scp "SELECT (SELECT count(*) FROM sift.check('facts_pa_shared')) + (SELECT count(*) FROM sift.check('facts_map_shared'))")" = "0"
