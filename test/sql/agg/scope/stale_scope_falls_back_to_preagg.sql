-- Derived sift_scope fallback chain:
-- 1. A stale/unbridged sift_scope (refresh = manual after base compaction) is
--    declined at plan time so a fresh sibling sift_preagg wins cleanly with
--    0 heap rereads and exact parity.
-- 2. A cached generic Sift Scope Summary plan embeds Sift Aggregate (using
--    sift_preagg when eligible) as its runtime fallback child instead of PG
--    Aggregate + Join, preserving exact parity under SERIALIZABLE and staged
--    same-transaction writes.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET sift.progress_notices = off;

CREATE SCHEMA scope_fb_test;
SET search_path = scope_fb_test, public;

CREATE TABLE maps (
    scope_id int4 NOT NULL,
    ent_id int4 NOT NULL,
    c2 timestamp
);
INSERT INTO maps (scope_id, ent_id, c2)
SELECT (g % 10) + 1, g, NULL
FROM generate_series(1, 200) g;
CREATE UNIQUE INDEX maps_active_pairs ON maps (ent_id, scope_id) WHERE c2 IS NULL;

CREATE TABLE facts (
    id int8 PRIMARY KEY,
    ent_id int4 NOT NULL,
    c1 int4 NOT NULL,
    dt date NOT NULL,
    val float8 NOT NULL,
    doc jsonb NOT NULL,
    c2 timestamp
);
INSERT INTO facts (id, ent_id, c1, dt, val, doc, c2)
SELECT
    g,
    ((g - 1) % 200) + 1,
    ((g - 1) % 3) + 1,
    DATE '2026-01-01' + ((g - 1) % 120),
    ((g % 100) / 10.0)::float8,
    jsonb_build_object('k1', ((g % 10) + 1)::float8, 'k2', ((g % 5) + 1)::float8),
    NULL
FROM generate_series(1, 30000) g;

CREATE INDEX facts_ent_dt_idx ON facts (ent_id, dt) WHERE c2 IS NULL;
CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, c1, dt, val, doc, c2)
WITH (key_order = 'ent_id, dt', paths = 'doc.* float8');

CREATE INDEX preagg_map ON facts USING sift_preagg (ent_id, dt, c1)
WITH (
    base = col_idx,
    unnest = 'doc.*',
    measures = 'avg(value), count(distinct id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule,
    refresh = manual
) WHERE c2 IS NULL;

CREATE INDEX preagg_val ON facts USING sift_preagg (ent_id, dt, c1)
WITH (
    base = col_idx,
    measures = 'count(*), sum(val), avg(val)',
    granularity = granule,
    refresh = manual
) WHERE c2 IS NULL;

CREATE INDEX scope_a ON facts USING sift_scope (ent_id, dt)
WITH (
    base = col_idx,
    pairs = 'maps(ent_id, scope_id) using maps_active_pairs',
    dims = 'c1',
    measures = 'val, doc.*: [6.0, 8.0]',
    refresh = manual
) WHERE c2 IS NULL;

VACUUM ANALYZE maps, facts;

-- Part 1: cached generic Sift Scope Summary plan embeds Sift Aggregate + preagg_val
-- as its runtime fallback child, verified under SERIALIZABLE and staged writes.
PREPARE p_scope(int4) AS
SELECT count(*) AS n, round(sum(f.val)::numeric, 4) AS s, round(avg(f.val)::numeric, 6) AS a
FROM facts f
JOIN maps m ON m.ent_id = f.ent_id
WHERE m.scope_id = $1 AND m.c2 IS NULL
  AND f.c2 IS NULL
  AND f.dt >= DATE '2026-02-01' AND f.dt < DATE '2026-04-15';

SET plan_cache_mode = force_generic_plan;

DO $$
DECLARE
    line text;
    plan_txt text := '';
BEGIN
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS) EXECUTE p_scope(1)' LOOP
        plan_txt := plan_txt || line || E'\n';
    END LOOP;
    IF plan_txt !~ 'Custom Scan \(Sift Scope Summary\)' THEN
        RAISE EXCEPTION 'expected Sift Scope Summary, got:%', plan_txt;
    END IF;
    IF plan_txt !~ 'Scope Source: Stored summary' THEN
        RAISE EXCEPTION 'expected Stored summary, got:%', plan_txt;
    END IF;
    IF plan_txt !~ '->\s+Custom Scan \(Sift Aggregate\)' THEN
        RAISE EXCEPTION 'expected Sift Aggregate fallback child, got:%', plan_txt;
    END IF;
END $$;

BEGIN TRANSACTION ISOLATION LEVEL SERIALIZABLE;
DO $$
DECLARE
    line text;
    plan_txt text := '';
    r_exec record;
    r_pg record;
BEGIN
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS) EXECUTE p_scope(1)' LOOP
        plan_txt := plan_txt || line || E'\n';
    END LOOP;
    IF plan_txt !~ 'Scope Fallback: serializable transactions require a join' THEN
        RAISE EXCEPTION 'expected serializable fallback, got:%', plan_txt;
    END IF;
    IF plan_txt !~ '->\s+Custom Scan \(Sift Aggregate\)' THEN
        RAISE EXCEPTION 'expected Sift Aggregate fallback child under SERIALIZABLE, got:%', plan_txt;
    END IF;
    EXECUTE 'EXECUTE p_scope(1)' INTO r_exec;
    PERFORM set_config('sift.enable_agg', 'off', true);
    SELECT count(*) AS n, round(sum(f.val)::numeric, 4) AS s, round(avg(f.val)::numeric, 6) AS a
    INTO r_pg
    FROM facts f
    JOIN maps m ON m.ent_id = f.ent_id
    WHERE m.scope_id = 1 AND m.c2 IS NULL
      AND f.c2 IS NULL
      AND f.dt >= DATE '2026-02-01' AND f.dt < DATE '2026-04-15';
    PERFORM set_config('sift.enable_agg', 'on', true);
    IF r_exec IS DISTINCT FROM r_pg THEN
        RAISE EXCEPTION 'SERIALIZABLE parity mismatch: % vs %', r_exec, r_pg;
    END IF;
END $$;
COMMIT;

-- Re-warm p_scope after set_config invalidation, then test staged same-tx write.
DEALLOCATE p_scope;
PREPARE p_scope(int4) AS
SELECT count(*) AS n, round(sum(f.val)::numeric, 4) AS s, round(avg(f.val)::numeric, 6) AS a
FROM facts f
JOIN maps m ON m.ent_id = f.ent_id
WHERE m.scope_id = $1 AND m.c2 IS NULL
  AND f.c2 IS NULL
  AND f.dt >= DATE '2026-02-01' AND f.dt < DATE '2026-04-15';
EXECUTE p_scope(1) \g /dev/null

BEGIN;
INSERT INTO facts VALUES (90001, 10, 1, DATE '2026-03-10', 9.0, '{"k1": 9.0, "k2": 4.0}', NULL);
DO $$
DECLARE
    line text;
    plan_txt text := '';
    r_exec record;
    r_pg record;
BEGIN
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS) EXECUTE p_scope(1)' LOOP
        plan_txt := plan_txt || line || E'\n';
    END LOOP;
    IF plan_txt !~ 'Scope Fallback: scope index has staged changes' THEN
        RAISE EXCEPTION 'expected staged fallback, got:%', plan_txt;
    END IF;
    IF plan_txt !~ '->\s+Custom Scan \(Sift Aggregate\)' OR plan_txt !~ 'Derived Index: preagg_val' THEN
        RAISE EXCEPTION 'expected Sift Aggregate + preagg_val under staged write, got:%', plan_txt;
    END IF;
    EXECUTE 'EXECUTE p_scope(1)' INTO r_exec;
    PERFORM set_config('sift.enable_agg', 'off', true);
    SELECT count(*) AS n, round(sum(f.val)::numeric, 4) AS s, round(avg(f.val)::numeric, 6) AS a
    INTO r_pg
    FROM facts f
    JOIN maps m ON m.ent_id = f.ent_id
    WHERE m.scope_id = 1 AND m.c2 IS NULL
      AND f.c2 IS NULL
      AND f.dt >= DATE '2026-02-01' AND f.dt < DATE '2026-04-15';
    PERFORM set_config('sift.enable_agg', 'on', true);
    IF r_exec IS DISTINCT FROM r_pg THEN
        RAISE EXCEPTION 'STAGED parity mismatch: % vs %', r_exec, r_pg;
    END IF;
END $$;
ROLLBACK;
DEALLOCATE p_scope;
RESET plan_cache_mode;

-- Part 2: stale/unbridged scope_a is declined at plan time so fresh preagg_map wins.
UPDATE facts SET c1 = (c1 % 3) + 1 WHERE id <= 5000;
VACUUM facts;
SELECT sift.maintain('col_idx') \g /dev/null
SELECT sift.maintain('preagg_map') \g /dev/null

DO $$
DECLARE
    q text := $q$
        SELECT f.c1, e.key, count(DISTINCT f.id) AS n, round(avg((e.value)::float8)::numeric, 6) AS avg_v
        FROM facts f
        JOIN maps m ON m.ent_id = f.ent_id
        CROSS JOIN LATERAL jsonb_each_text(f.doc) e(key, value)
        WHERE m.scope_id = 1 AND m.c2 IS NULL
          AND f.c2 IS NULL
          AND f.dt >= DATE '2026-02-05' AND f.dt <= DATE '2026-03-25'
        GROUP BY f.c1, e.key
        ORDER BY f.c1, e.key
    $q$;
    line text;
    plan_txt text := '';
    rereads int;
    d1 int;
    d2 int;
BEGIN
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS) ' || q LOOP
        plan_txt := plan_txt || line || E'\n';
    END LOOP;
    IF plan_txt !~ 'Custom Scan \(Sift Aggregate\)' THEN
        RAISE EXCEPTION 'expected Sift Aggregate when scope_a is stale/unbridged, got:%', plan_txt;
    END IF;
    IF plan_txt !~ 'Derived Index: preagg_map' THEN
        RAISE EXCEPTION 'expected Derived Index: preagg_map, got:%', plan_txt;
    END IF;
    IF plan_txt ~ 'Sift Scope Summary' THEN
        RAISE EXCEPTION 'stale/unbridged scope_a must be declined at plan time, got:%', plan_txt;
    END IF;
    rereads := coalesce((regexp_match(plan_txt, 'Rows Reread From Heap: ([0-9]+)'))[1]::int, 0);
    IF rereads <> 0 THEN
        RAISE EXCEPTION 'expected 0 heap rereads, got %', rereads;
    END IF;

    EXECUTE 'CREATE TEMP TABLE r_sift AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'CREATE TEMP TABLE r_pg AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO d1 FROM (SELECT * FROM r_sift EXCEPT ALL SELECT * FROM r_pg) t;
    SELECT count(*) INTO d2 FROM (SELECT * FROM r_pg EXCEPT ALL SELECT * FROM r_sift) t;
    IF d1 <> 0 OR d2 <> 0 THEN
        RAISE EXCEPTION 'stale scope fallback parity mismatch: %/%', d1, d2;
    END IF;
    DROP TABLE r_sift, r_pg;
END $$;

SELECT 'ok' AS stale_scope_fallback_chain;

DROP SCHEMA scope_fb_test CASCADE;
DROP EXTENSION pg_sift;
