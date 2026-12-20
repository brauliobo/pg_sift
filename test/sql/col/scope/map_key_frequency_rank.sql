\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '64MB';
SET sift.async_maintenance = off;

CREATE OR REPLACE FUNCTION pg_temp.check_map_key(idx text, q text, OUT parity boolean, OUT stored boolean)
LANGUAGE plpgsql AS $$
DECLARE
    plan json;
    actual jsonb;
    expected jsonb;
    wrapped text := format('SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)) FROM (%s) t', q);
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE wrapped INTO expected;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, FORMAT JSON) '
            'CREATE TEMP TABLE got ON COMMIT DROP AS ' || q INTO plan;
    SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)) INTO actual FROM got t;
    parity := expected IS NOT NULL AND actual = expected;
    stored := plan->0->'Plan'->>'Custom Plan Provider' = 'Sift Scope Summary'
              AND plan->0->'Plan'->>'Scope Index' = idx || ' (_scope)'
              AND plan->0->'Plan'->>'Scope Source' = 'Stored summary';
END $$;

CREATE TABLE mk_mem(entity_id int, k int, PRIMARY KEY(entity_id, k));
INSERT INTO mk_mem SELECT i, 1 FROM generate_series(1, 128) i;
CREATE TABLE mk_facts(id int PRIMARY KEY, entity_id int, ts date, doc jsonb);
INSERT INTO mk_facts
SELECT i, 1 + (i - 1) / 256, date '2024-01-01' + i % 28,
       jsonb_build_object('z', i % 11, 'a' || lpad((i % 40)::text, 2, '0'), i % 7)
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) mk_facts, mk_mem;

CREATE INDEX mk_base ON mk_facts USING sift_col(id, entity_id, ts, doc)
    WITH (key_order='entity_id,ts', paths='doc.* float8', preagg='basic');
CREATE INDEX mk_scope ON mk_facts USING sift_scope(entity_id, ts)
    WITH (base=mk_base, pairs='mk_mem(entity_id,k)', measures='doc.*', refresh='manual');

BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT 'frequent key', * FROM pg_temp.check_map_key('mk_scope', $q$
    SELECT count(*), avg((doc->>'z')::float8)
    FROM mk_facts
    WHERE entity_id IN (SELECT entity_id FROM mk_mem WHERE k = 1)
$q$);
COMMIT;

-- Refresh adding rows that shift frequencies: the existing stored summary
-- stays consistent and continues to answer the frequent key with parity.
INSERT INTO mk_facts
SELECT i, 1 + (i - 1) % 128, date '2024-02-01' + i % 28,
       jsonb_build_object('z', i % 11, 'a00', i % 7)
FROM generate_series(32769, 36864) i;
VACUUM (ANALYZE) mk_facts;
SELECT sift.col_maintain('mk_base') IS NOT NULL AS base_refreshed;
SELECT sift.maintain('mk_scope') IS NOT NULL AS scope_refreshed;

BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT 'after refresh', * FROM pg_temp.check_map_key('mk_scope', $q$
    SELECT count(*), avg((doc->>'z')::float8)
    FROM mk_facts
    WHERE entity_id IN (SELECT entity_id FROM mk_mem WHERE k = 1)
$q$);
COMMIT;

DROP TABLE mk_facts, mk_mem CASCADE;
DROP EXTENSION pg_sift;
