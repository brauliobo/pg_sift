\set ON_ERROR_STOP 1
-- Regression test: no-op and 1-part maintain() of a list_lookup preagg
-- do not open every clean derived part header or read lookup route leaves
-- when lookup journals are unchanged, and still pick up lookup changes.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;

CREATE TABLE nc_ents (entity_id int PRIMARY KEY, kind text COLLATE "C" NOT NULL);
CREATE TABLE nc_maps (
    id int PRIMARY KEY,
    kind text COLLATE "C" NOT NULL,
    k1 text COLLATE "C" NOT NULL,
    k2 text COLLATE "C" NOT NULL,
    out_k1 text COLLATE "C",
    out_k2 text COLLATE "C"
);
CREATE UNIQUE INDEX nc_maps_key ON nc_maps (kind, k1, k2);
CREATE INDEX nc_ents_j ON nc_ents USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX nc_maps_j ON nc_maps USING sift_col (id) WITH (track_changes = 'id');

CREATE TABLE nc_facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO nc_ents SELECT i, 'k_' || (i % 10)::text FROM generate_series(1, 200) i;
INSERT INTO nc_maps
SELECT i,
       'k_' || ((i - 1) % 10)::text,
       'a_' || (((i - 1) / 10) % 200)::text,
       'x_0',
       'out_a_' || (i % 20)::text,
       'out_x_' || (i % 5)::text
FROM generate_series(1, 2000) i;

-- 200 daily time-sliced L1 parts (50 rows each = 10,000 rows).
CREATE INDEX nc_facts_col ON nc_facts USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (key_order = 'ts, id',
      time_slice = 'day',
      paths = 'doc.items[]{k1 astext, k2 astext, tag astext, val float8}, doc.m.* float8',
      preagg = 'off');

INSERT INTO nc_facts
SELECT (b - 1) * 50 + i,
       1 + (i % 200),
       DATE '2024-01-01' + b,
       NULL,
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'a_' || (b % 200)::text, 'k2', 'x_0', 'tag', CASE WHEN i % 2 = 0 THEN 'p' ELSE 'q' END, 'val', (i % 10) + 1)
           ),
           'm', jsonb_build_object('s1', (i % 10) + 1)
       )
FROM generate_series(1, 200) b, generate_series(1, 50) i;

VACUUM (FREEZE, ANALYZE) nc_ents, nc_maps, nc_facts;
SELECT (sift.maintain('nc_facts_col')).status AS base_maint;

SELECT $$entity_id -> nc_ents(entity_id, kind) | nc_maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 IS NOT NULL$$ AS lkp \gset

CREATE INDEX nc_preagg_map ON nc_facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.m.*', measures = 'avg(value), count(value)', granularity = 'granule', refresh = 'manual')
WHERE deleted_at IS NULL;

CREATE INDEX nc_preagg_lk ON nc_facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.items', dims = 'out_k1, out_k2',
      measures = 'avg(val), count(val), per_fact',
      element_enum = 'tag', granularity = 'granule', list_lookup = :'lkp', refresh = 'manual')
WHERE deleted_at IS NULL;

-- Warm buffers once.
SELECT (sift.maintain('nc_preagg_map')).status AS map_warm;
SELECT (sift.maintain('nc_preagg_lk')).status AS lk_warm;

CREATE TEMP TABLE nc_metrics (map_noop bigint, lk_noop bigint);

DO $$
DECLARE
    p_map_noop json;
    p_lk_noop json;
    map_noop_hits bigint;
    lk_noop_hits bigint;
    base_parts bigint;
BEGIN
    SELECT count(*) INTO base_parts FROM sift.parts('nc_facts_col') WHERE level > 0;
    IF base_parts <> 200 THEN
        RAISE EXCEPTION 'expected 200 base parts, got %', base_parts;
    END IF;

    -- 1. 0-change no-op maintain must not open all 200 clean part headers.
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT sift.maintain(''nc_preagg_map'')' INTO p_map_noop;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT sift.maintain(''nc_preagg_lk'')' INTO p_lk_noop;
    map_noop_hits := (p_map_noop->0->'Plan'->>'Shared Hit Blocks')::bigint + (p_map_noop->0->'Plan'->>'Shared Read Blocks')::bigint;
    lk_noop_hits  := (p_lk_noop->0->'Plan'->>'Shared Hit Blocks')::bigint  + (p_lk_noop->0->'Plan'->>'Shared Read Blocks')::bigint;

    IF lk_noop_hits >= base_parts THEN
        RAISE EXCEPTION 'list_lookup no-op maintain scaled with part count: lk_noop_hits=% vs base_parts=% (map_noop_hits=%)',
            lk_noop_hits, base_parts, map_noop_hits;
    END IF;
    INSERT INTO nc_metrics VALUES (map_noop_hits, lk_noop_hits);
END $$;

-- 2. Dirty 1 row in the last part (#200) with zero lookup changes.
DELETE FROM nc_facts WHERE id = 10000;
VACUUM (FREEZE) nc_facts;
SELECT (sift.maintain('nc_facts_col')).status AS base_after_del;

DO $$
DECLARE
    p_map_1p json;
    p_lk_1p json;
    map_1p_hits bigint;
    lk_1p_hits bigint;
    diff_cnt bigint;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT sift.maintain(''nc_preagg_map'')' INTO p_map_1p;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT sift.maintain(''nc_preagg_lk'')' INTO p_lk_1p;
    map_1p_hits := (p_map_1p->0->'Plan'->>'Shared Hit Blocks')::bigint + (p_map_1p->0->'Plan'->>'Shared Read Blocks')::bigint;
    lk_1p_hits  := (p_lk_1p->0->'Plan'->>'Shared Hit Blocks')::bigint  + (p_lk_1p->0->'Plan'->>'Shared Read Blocks')::bigint;

    IF lk_1p_hits > map_1p_hits + 130 THEN
        RAISE EXCEPTION 'list_lookup 1-part refresh read too many clean headers: lk_1p_hits=% vs map_1p_hits=% (limit <= %)',
            lk_1p_hits, map_1p_hits, map_1p_hits + 130;
    END IF;

    -- Bidirectional parity after 1-row delete + refresh.
    CREATE TEMP TABLE nc_on1 AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM nc_facts f
    JOIN nc_ents e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN nc_maps m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
    GROUP BY 1;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    CREATE TEMP TABLE nc_off1 AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM nc_facts f
    JOIN nc_ents e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN nc_maps m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
    GROUP BY 1;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM nc_on1 EXCEPT ALL SELECT * FROM nc_off1)
        UNION ALL
        (SELECT * FROM nc_off1 EXCEPT ALL SELECT * FROM nc_on1)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch after 1-part refresh: % rows', diff_cnt;
    END IF;
END $$;

-- 3. Lookup change must still be picked up with bidirectional parity.
UPDATE nc_maps SET out_k1 = 'out_a_updated' WHERE id = 1;
SELECT (sift.maintain('nc_preagg_lk')).status AS lk_after_map_upd;

DO $$
DECLARE
    diff_cnt bigint;
BEGIN
    CREATE TEMP TABLE nc_on2 AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM nc_facts f
    JOIN nc_ents e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN nc_maps m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
    GROUP BY 1;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    CREATE TEMP TABLE nc_off2 AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM nc_facts f
    JOIN nc_ents e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN nc_maps m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
    GROUP BY 1;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM nc_on2 EXCEPT ALL SELECT * FROM nc_off2)
        UNION ALL
        (SELECT * FROM nc_off2 EXCEPT ALL SELECT * FROM nc_on2)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch after lookup update: % rows', diff_cnt;
    END IF;
END $$;

DROP TABLE nc_facts, nc_ents, nc_maps CASCADE;
DROP EXTENSION pg_sift;
