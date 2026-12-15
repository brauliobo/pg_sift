#!/usr/bin/env bash
# Format 2.4 Architecture Lane rc9-arch-family:
# - Multi-cube index families with persisted semantic/cost metadata (capability bit 43)
# - Unified calendar refinement (day -> week, day -> month -> quarter -> year; never week -> month)
# - Sparse conditional state streams (FILTER without Cartesian dimension promotion)
# - 6 query families served by 2 sift_preagg indexes with 0 scanned raw granules,
#   bidirectional EXCEPT ALL parity against native PG, and sift.check = 0.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 14

node_init fam 1 "shared_preload_libraries = ''
autovacuum = off
sift.format_version = '2.4'
sift.test_create_format1 = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
jit = off
timezone = 'UTC'"
node_start fam || bail "start node fam"

sql fam <<'SQL' >/dev/null || bail "setup schema and indexes"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE TABLE dim_entities (
    entity_id int PRIMARY KEY,
    cat       text NOT NULL,
    region    text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO dim_entities
SELECT g,
       (ARRAY['alpha','beta','gamma','delta','epsilon','zeta'])[1 + (g % 6)],
       (ARRAY['north','south','east','west'])[1 + (g % 4)]
FROM generate_series(1, 24) g;

CREATE TABLE facts (
    id         int PRIMARY KEY,
    entity_id  int NOT NULL,
    event_date date NOT NULL,
    day        int NOT NULL,
    cat        text NOT NULL,
    region     text NOT NULL,
    flag       boolean NOT NULL,
    tier       int NOT NULL,
    amount     int NOT NULL,
    score      float8 NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT g,
       1 + (g % 24),
       DATE '2025-01-01' + ((g * 3) % 360),
       1 + (g % 20),
       (ARRAY['alpha','beta','gamma','delta','epsilon','zeta'])[1 + (g % 6)],
       (ARRAY['north','south','east','west'])[1 + ((g / 7) % 4)],
       (g % 5 = 0),
       1 + (g % 5),
       ((g % 97) + 1) * 10,
       ((g % 41) + 1) * 0.5
FROM generate_series(1, 8192) g;

CREATE INDEX facts_col ON facts
    USING sift_col (id, entity_id, event_date, day, cat, region, flag, tier, amount, score)
    WITH (key_order = 'day, id', preagg = 'off', track_changes = 'id');

-- Index 1: Multi-cube family + sparse conditional state streams (flag, tier NOT promoted to dims)
CREATE INDEX facts_pa_family ON facts
    USING sift_preagg (day, cat, region)
    WITH (
        base = 'facts_col',
        granularity = 'granule',
        measures = 'count(*), sum(amount), avg(score), count(*) FILTER (WHERE flag = true), sum(amount) FILTER (WHERE tier >= 3)',
        grouping_sets = '(day, cat), (day, region), (cat, region), ()'
    );

-- Index 2: Calendar day cube serving day -> week, day -> month -> quarter -> year refinement
CREATE INDEX facts_pa_cal ON facts
    USING sift_preagg (entity_id, date_trunc('day', event_date::timestamp))
    WITH (
        base = 'facts_col',
        granularity = 'granule',
        measures = 'count(*), sum(amount), count(DISTINCT id)'
    );

VACUUM (FREEZE, ANALYZE) dim_entities, facts;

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

# Verify Format 2.4 minor and sift.check = 0
check "facts_pa_family uses Format 2.4" test "$(sql fam "SELECT major || '.' || minor FROM sift.index_format('facts_pa_family')")" = "2.4"
check "facts_pa_family sift.check is 0" test "$(sql fam "SELECT count(*) FROM sift.check('facts_pa_family')")" = "0"
check "facts_pa_cal sift.check is 0" test "$(sql fam "SELECT count(*) FROM sift.check('facts_pa_cal')")" = "0"

# Family 1: (day, cat) cube rollup
q1="SELECT day, cat, count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts GROUP BY day, cat ORDER BY day, cat"
check "family 1 (day, cat) zero raw granules" test "$(sql fam "SELECT public.preagg_zero_raw(\$\$${q1}\$\$)")" = "t"
check "family 1 (day, cat) EXCEPT ALL parity" test "$(sql fam "SELECT public.except_all_parity(\$\$${q1}\$\$)")" = "t"

# Family 2: (cat, region) cube rollup
q2="SELECT cat, region, count(*), sum(amount) FROM facts GROUP BY cat, region ORDER BY cat, region"
check "family 2 (cat, region) zero raw + parity" test "$(sql fam "SELECT public.preagg_zero_raw(\$\$${q2}\$\$) AND public.except_all_parity(\$\$${q2}\$\$)")" = "t"

# Family 3: () grand total cube
q3="SELECT count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts"
check "family 3 () grand total zero raw + parity" test "$(sql fam "SELECT public.preagg_zero_raw(\$\$${q3}\$\$) AND public.except_all_parity(\$\$${q3}\$\$)")" = "t"

# Family 4: Sparse conditional state streams (flag, tier not Cartesian dims)
q4="SELECT day, cat, count(*), count(*) FILTER (WHERE flag = true), sum(amount) FILTER (WHERE tier >= 3) FROM facts GROUP BY day, cat ORDER BY day, cat"
check "family 4 sparse conditional streams zero raw + parity" test "$(sql fam "SELECT public.preagg_zero_raw(\$\$${q4}\$\$) AND public.except_all_parity(\$\$${q4}\$\$)")" = "t"

# Family 5a: Unified calendar refinement day -> week
q5w="SELECT date_trunc('week', event_date::timestamp) AS wk, count(*), sum(amount) FROM facts GROUP BY 1 ORDER BY 1"
check "family 5a calendar day->week zero raw + parity" test "$(sql fam "SELECT public.preagg_zero_raw(\$\$${q5w}\$\$) AND public.except_all_parity(\$\$${q5w}\$\$)")" = "t"

# Family 5b: Unified calendar refinement day -> month -> quarter -> year
q5m="SELECT date_trunc('month', event_date::timestamp) AS mo, count(*), sum(amount), count(DISTINCT id) FROM facts GROUP BY 1 ORDER BY 1"
q5q="SELECT date_trunc('quarter', event_date::timestamp) AS qtr, count(*), sum(amount) FROM facts GROUP BY 1 ORDER BY 1"
q5y="SELECT date_trunc('year', event_date::timestamp) AS yr, count(*), sum(amount) FROM facts GROUP BY 1 ORDER BY 1"
check "family 5b calendar day->month/quarter/year zero raw + parity" test "$(sql fam "SELECT public.preagg_zero_raw(\$\$${q5m}\$\$) AND public.except_all_parity(\$\$${q5m}\$\$) AND public.preagg_zero_raw(\$\$${q5q}\$\$) AND public.except_all_parity(\$\$${q5q}\$\$) AND public.preagg_zero_raw(\$\$${q5y}\$\$) AND public.except_all_parity(\$\$${q5y}\$\$)")" = "t"

# Negative test: week cube must NEVER refine to month (still returns exact PG parity via scan)
sql fam <<'SQL' >/dev/null || bail "create week-only index"
DROP INDEX facts_pa_cal;
CREATE INDEX facts_pa_week ON facts
    USING sift_preagg (entity_id, date_trunc('week', event_date::timestamp))
    WITH (base = 'facts_col', granularity = 'granule', measures = 'count(*), sum(amount)');
SQL
q_wk_to_mo="SELECT date_trunc('month', event_date::timestamp) AS mo, count(*), sum(amount) FROM facts GROUP BY 1 ORDER BY 1"
check "week cube never refines to month" test "$(sql fam "SELECT NOT public.preagg_zero_raw(\$\$${q_wk_to_mo}\$\$) AND public.except_all_parity(\$\$${q_wk_to_mo}\$\$)")" = "t"

# Family 6: Incremental DML + maintain + sift.check = 0
sql fam <<'SQL' >/dev/null || bail "dml and maintain"
INSERT INTO facts
SELECT g, 1 + (g % 24), DATE '2025-01-01' + ((g * 3) % 360), 1 + (g % 20),
       (ARRAY['alpha','beta','gamma','delta','epsilon','zeta'])[1 + (g % 6)],
       (ARRAY['north','south','east','west'])[1 + ((g / 7) % 4)],
       (g % 5 = 0), 1 + (g % 5), ((g % 53) + 1) * 10, ((g % 29) + 1) * 0.5
FROM generate_series(8193, 9216) g;
UPDATE facts SET amount = amount + 20, flag = NOT flag WHERE id % 17 = 0 AND id <= 8192;
DELETE FROM facts WHERE id % 29 = 0 AND id <= 8192;
VACUUM (FREEZE, ANALYZE) facts;
SELECT sift.maintain('facts_col');
SELECT sift.maintain('facts_pa_family');
SELECT sift.maintain('facts_pa_week');
SQL

check "family 6 after DML sparse cond zero raw + parity" test "$(sql fam "SELECT public.preagg_zero_raw(\$\$${q4}\$\$) AND public.except_all_parity(\$\$${q4}\$\$)")" = "t"
check "facts_pa_family sift.check is 0 after DML" test "$(sql fam "SELECT count(*) FROM sift.check('facts_pa_family')")" = "0"
check "facts_pa_week sift.check is 0 after DML" test "$(sql fam "SELECT count(*) FROM sift.check('facts_pa_week')")" = "0"
