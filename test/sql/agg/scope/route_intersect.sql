-- Regression test: when a Sift Aggregate query intersects two scoped member
-- sets on the same base index, Scope Route intersects both scope routers
-- before probing a covering sift_preagg index.

SET sift.test_create_format1 = off;
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET synchronize_seqscans = off;
SET work_mem = '256MB';

DROP TABLE IF EXISTS mem2, mem1, facts CASCADE;

CREATE TABLE mem1 (k1 int NOT NULL, ent_id int NOT NULL);
CREATE TABLE mem2 (k2 int NOT NULL, ent_id int NOT NULL);
CREATE TABLE facts (
    id      bigint NOT NULL,
    ent_id  int NOT NULL,
    d       date NOT NULL,
    c1      int NOT NULL,
    c2      int NOT NULL,
    val     bigint NOT NULL
);

-- 32 date buckets (granules): bucket g holds entities {g, g + 32}.
-- mem1(k1 = 1) = {1..16}  -> ~50% of granules (below the 60% route cap).
-- mem2(k2 = 1) = {16..31} -> ~50% of granules (below the 60% route cap).
-- Intersection = {16}     -> 1 date bucket (1-2 granules).
-- mem2(k2 = 2) = {18..32} -> disjoint from mem1(k1 = 1) (0 granules).
INSERT INTO mem1 SELECT 1, e FROM generate_series(1, 16) e;
INSERT INTO mem2 SELECT 1, e FROM generate_series(16, 31) e;
INSERT INTO mem2 SELECT 2, e FROM generate_series(18, 32) e;
CREATE UNIQUE INDEX mem1_pk ON mem1 (ent_id, k1);
CREATE UNIQUE INDEX mem2_pk ON mem2 (ent_id, k2);

INSERT INTO facts
SELECT ((g - 1) * 8192 + (slot * 4096) + i)::bigint,
       g + slot * 32,
       date '2025-01-01' + (g - 1),
       (i % 4) + 1,
       (i % 200) + 1,
       ((i % 10) + 1)::bigint
FROM generate_series(1, 32) g,
     generate_series(0, 1) slot,
     generate_series(1, 4096) i;

VACUUM (FREEZE, ANALYZE) facts, mem1, mem2;

SET client_min_messages = warning;
CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, d, c1, c2, val)
  WITH (key_order = 'd, ent_id');
CREATE INDEX scope_a ON facts USING sift_scope (ent_id, d)
  WITH (base = col_idx, pairs = 'mem1(ent_id, k1)', measures = 'val', refresh = 'manual');
CREATE INDEX scope_b ON facts USING sift_scope (ent_id, d)
  WITH (base = col_idx, pairs = 'mem2(ent_id, k2)', measures = 'val', refresh = 'manual');
CREATE INDEX preagg_a ON facts USING sift_preagg (ent_id, c1, c2) INCLUDE (val)
  WITH (base = col_idx, measures = 'count(*), sum(val)', granularity = 'granule');
ANALYZE facts, mem1, mem2;
RESET client_min_messages;

DO $$
DECLARE
    q_hit text := $q$
        SELECT c1, count(*) AS cnt, sum(val) AS tot
        FROM facts
        WHERE ent_id IN (SELECT ent_id FROM mem1 WHERE k1 = 1)
          AND ent_id IN (SELECT ent_id FROM mem2 WHERE k2 = 1)
          AND c2 = 7
        GROUP BY c1
        ORDER BY c1
    $q$;
    q_empty text := $q$
        SELECT c1, count(*) AS cnt, sum(val) AS tot
        FROM facts
        WHERE ent_id IN (SELECT ent_id FROM mem1 WHERE k1 = 1)
          AND ent_id IN (SELECT ent_id FROM mem2 WHERE k2 = 2)
          AND c2 = 7
        GROUP BY c1
        ORDER BY c1
    $q$;
    check_sift  bool := current_setting('server_version_num')::int >= 180000;
    on_rows     jsonb;
    off_rows    jsonb;
    plan        jsonb;
    node        jsonb;
    kept        int;
    total       int;
    derived_idx text;
    preagg_grans int;
BEGIN
    -- 1. Narrow intersection ({16}): parity + intersected router pruning.
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_hit) INTO on_rows;
    SET LOCAL sift.enable_agg = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_hit) INTO off_rows;
    SET LOCAL sift.enable_agg = on;
    IF on_rows IS DISTINCT FROM off_rows THEN
        RAISE EXCEPTION 'hit parity mismatch: on=% off=%', on_rows, off_rows;
    END IF;

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q_hit INTO plan;
    node := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    derived_idx := node->>'Derived Index';
    kept := COALESCE((node->>'Scope Granules Kept')::int, -1);
    total := COALESCE((node->>'Scope Granules Total')::int, -1);
    IF derived_idx IS DISTINCT FROM 'preagg_a' OR kept < 0 OR kept > 4 THEN
        RAISE EXCEPTION 'hit route fail: derived=% kept=%/%', derived_idx, kept, total;
    END IF;
    IF check_sift THEN
        preagg_grans := COALESCE((node->'Sift'->'Derived Coverage'->>'Direct Granules')::int, -1);
        IF preagg_grans < 0 OR preagg_grans > 4 THEN
            RAISE EXCEPTION 'hit preagg granules fail: direct=%', preagg_grans;
        END IF;
    END IF;
    RAISE NOTICE 'dual_scope_hit: ok';

    -- 2. Disjoint intersection (empty): parity + 0 granules kept.
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_empty) INTO on_rows;
    SET LOCAL sift.enable_agg = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_empty) INTO off_rows;
    SET LOCAL sift.enable_agg = on;
    IF on_rows IS DISTINCT FROM off_rows OR on_rows <> '[]'::jsonb THEN
        RAISE EXCEPTION 'empty parity mismatch: on=% off=%', on_rows, off_rows;
    END IF;

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q_empty INTO plan;
    node := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    kept := COALESCE((node->>'Scope Granules Kept')::int, -1);
    IF kept <> 0 THEN
        RAISE EXCEPTION 'empty route fail: route=% kept=%/%', node->>'Scope Route', kept, node->>'Scope Granules Total';
    END IF;
    RAISE NOTICE 'dual_scope_empty: ok';
END $$;

DROP TABLE mem2, mem1, facts CASCADE;
DROP EXTENSION pg_sift;
