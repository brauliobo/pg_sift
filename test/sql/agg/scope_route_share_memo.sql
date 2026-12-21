-- Regression test: planning multi-arm scoped queries memoizes scope-route
-- share and key-state lookups in sift_col_plan_memo() and stores the route
-- reason on SiftAggScopeRoute so explain_refusals=on does not re-estimate.
--
-- Asserts deterministic counters only (no wall-clock timing):
--   1. Exact result parity vs sift-off.
--   2. Warm planning scope_hot cache-hit delta <= 16.
--   3. Warm planning shared buffer hit delta vs sift-off <= 12.
--   4. Enabling sift.explain_refusals=on adds 0 extra scope_hot hits and
--      0 extra shared buffer hits.

\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '256MB';

DROP TABLE IF EXISTS mem1, mem2, ents, facts CASCADE;

CREATE TABLE ents (
    id      int PRIMARY KEY,
    kind    text NOT NULL
);

CREATE TABLE mem1 (
    id         serial PRIMARY KEY,
    scope_id   int NOT NULL,
    entity_id  int NOT NULL,
    deleted_at timestamp
);

CREATE TABLE mem2 (
    id         serial PRIMARY KEY,
    scope_id   int NOT NULL,
    entity_id  int NOT NULL,
    deleted_at timestamp
);

CREATE TABLE facts (
    id          int NOT NULL,
    entity_id   int NOT NULL,
    dim1        int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    val         float8 NOT NULL
);

INSERT INTO ents (id, kind)
SELECT e, 'k' || (e % 4)
FROM generate_series(1, 300) AS e;

-- Scope 1 in mem1 has 200 scattered entities (high granule overlap ->
-- card_route_share > 0.60 -> triggers exact router count).
INSERT INTO mem1 (scope_id, entity_id, deleted_at)
SELECT 1, e, NULL::timestamp
FROM generate_series(1, 200) AS e
UNION ALL
SELECT 2, e, NULL::timestamp
FROM generate_series(201, 210) AS e;

INSERT INTO mem2 (scope_id, entity_id, deleted_at)
SELECT 1, e, NULL::timestamp
FROM generate_series(1, 150) AS e
UNION ALL
SELECT 2, e, NULL::timestamp
FROM generate_series(151, 160) AS e;

CREATE UNIQUE INDEX mem1_active_idx ON mem1 (scope_id, entity_id) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX mem2_active_idx ON mem2 (scope_id, entity_id) WHERE deleted_at IS NULL;

INSERT INTO facts (id, entity_id, dim1, ts, deleted_at, val)
SELECT
    g,
    1 + ((g - 1) % 300),
    1 + ((g - 1) % 6),
    DATE '2025-01-01' + ((g - 1) % 365),
    NULL::timestamp,
    5.0 + ((g * 7) % 50) / 10.0
FROM generate_series(1, 60000) AS g; -- 60k rows populate multiple scope granules so warm memo cache-hit delta is bounded

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim1, ts, deleted_at, val)
WITH (track_changes = id);

CREATE INDEX facts_scope_a ON facts USING sift_scope (entity_id, ts)
WITH (
    base = facts_col,
    pairs = 'mem1(entity_id, scope_id) using mem1_active_idx',
    dims = 'dim1',
    measures = 'val'
) WHERE deleted_at IS NULL;

CREATE INDEX facts_scope_b ON facts USING sift_scope (entity_id, ts)
WITH (
    base = facts_col,
    pairs = 'mem2(entity_id, scope_id) using mem2_active_idx',
    dims = 'dim1',
    measures = 'val'
) WHERE deleted_at IS NULL;

VACUUM ANALYZE ents, mem1, mem2, facts;

CREATE OR REPLACE FUNCTION pg_temp.plan_stats(
    sql_text    text,
    use_sift    boolean,
    refusals_on boolean,
    OUT shared_hits bigint,
    OUT scope_hot_hits bigint,
    OUT part_cache_hits bigint
) LANGUAGE plpgsql AS $$
DECLARE
    sh0 bigint;
    pc0 bigint;
    sh1 bigint;
    pc1 bigint;
    plan_json jsonb;
BEGIN
    IF use_sift THEN
        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
    ELSE
        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
    END IF;

    IF refusals_on THEN
        SET LOCAL sift.explain_refusals = on;
    ELSE
        SET LOCAL sift.explain_refusals = off;
    END IF;

    SELECT coalesce(sum(hits) FILTER (WHERE name = 'scope_hot'), 0),
           coalesce(sum(hits) FILTER (WHERE name = 'col_f2_part_cache'), 0)
    INTO sh0, pc0
    FROM sift.cache_stats('all');

    EXECUTE 'EXPLAIN (SUMMARY ON, BUFFERS, FORMAT JSON) ' || sql_text INTO plan_json;

    SELECT coalesce(sum(hits) FILTER (WHERE name = 'scope_hot'), 0),
           coalesce(sum(hits) FILTER (WHERE name = 'col_f2_part_cache'), 0)
    INTO sh1, pc1
    FROM sift.cache_stats('all');

    shared_hits := coalesce((plan_json->0->'Planning'->>'Shared Hit Blocks')::bigint, 0);
    scope_hot_hits := sh1 - sh0;
    part_cache_hits := pc1 - pc0;
END;
$$;

DO $$
DECLARE
    q text := $q$
        WITH f AS NOT MATERIALIZED (
            SELECT id, entity_id, dim1, val, 'p1'::text AS period
            FROM facts
            WHERE deleted_at IS NULL
              AND ts >= DATE '2025-01-15' AND ts <= DATE '2025-02-14'
              AND entity_id IN (SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
              AND entity_id IN (SELECT entity_id FROM mem2 WHERE deleted_at IS NULL AND scope_id = 1)
            UNION ALL
            SELECT id, entity_id, dim1, val, 'p2'::text AS period
            FROM facts
            WHERE deleted_at IS NULL
              AND ts >= DATE '2025-07-15' AND ts <= DATE '2025-08-14'
              AND entity_id IN (SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
              AND entity_id IN (SELECT entity_id FROM mem2 WHERE deleted_at IS NULL AND scope_id = 1)
        )
        SELECT period, dim1, count(*) AS cnt, round(avg(val)::numeric, 6) AS avg_v
        FROM f
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
    off_rows jsonb;
    on_rows  jsonb;
    s_off    record;
    s_on     record;
    s_ref    record;
    buf_delta bigint;
    ref_buf_delta bigint;
    ref_hot_delta bigint;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q) INTO off_rows;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q) INTO on_rows;

    IF off_rows IS DISTINCT FROM on_rows THEN
        RAISE EXCEPTION 'Parity mismatch: off=% on=%', off_rows, on_rows;
    END IF;

    PERFORM * FROM pg_temp.plan_stats(q, false, false);
    PERFORM * FROM pg_temp.plan_stats(q, true, false);

    SELECT * INTO s_off FROM pg_temp.plan_stats(q, false, false);
    SELECT * INTO s_on  FROM pg_temp.plan_stats(q, true,  false);
    SELECT * INTO s_ref FROM pg_temp.plan_stats(q, true,  true);

    buf_delta := s_on.shared_hits - s_off.shared_hits;
    ref_buf_delta := s_ref.shared_hits - s_on.shared_hits;
    ref_hot_delta := s_ref.scope_hot_hits - s_on.scope_hot_hits;

    IF s_on.scope_hot_hits > 16 THEN
        RAISE EXCEPTION 'warm planning touched scope_hot % times (expected <= 16)',
            s_on.scope_hot_hits;
    END IF;
    IF buf_delta > 12 THEN
        RAISE EXCEPTION 'warm planning added +% shared buffer hits over sift-off (on=% off=%, expected <= 12)',
            buf_delta, s_on.shared_hits, s_off.shared_hits;
    END IF;
    IF ref_buf_delta > 0 OR ref_hot_delta > 0 THEN
        RAISE EXCEPTION 'sift.explain_refusals=on added +% shared buffer hits and +% scope_hot hits',
            ref_buf_delta, ref_hot_delta;
    END IF;

    RAISE NOTICE 'ok: buf_delta=% scope_hot=% ref_buf_delta=% ref_hot_delta=%',
        buf_delta, s_on.scope_hot_hits, ref_buf_delta, ref_hot_delta;
END;
$$;

DROP TABLE mem1, mem2, ents, facts CASCADE;
DROP EXTENSION pg_sift;
