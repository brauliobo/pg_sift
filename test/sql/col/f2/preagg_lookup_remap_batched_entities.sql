-- Verify that lookup remap and refs_match probe entities in batches,
-- keeping buffer cost close to a base rescan with full result parity.
\set ON_ERROR_STOP 1
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE rb_ents (entity_id int PRIMARY KEY, kind text COLLATE "C" NOT NULL);
CREATE TABLE rb_maps (
    id int PRIMARY KEY,
    kind text COLLATE "C" NOT NULL,
    k1 text COLLATE "C" NOT NULL,
    k2 text COLLATE "C" NOT NULL,
    out_k1 text COLLATE "C",
    out_k2 text COLLATE "C"
);
CREATE UNIQUE INDEX rb_maps_key ON rb_maps (kind, k1, k2);
CREATE INDEX rb_ents_j ON rb_ents USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX rb_maps_j ON rb_maps USING sift_col (id) WITH (track_changes = 'id');

CREATE TABLE rb_facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO rb_ents SELECT i, 'k_' || (i % 10)::text FROM generate_series(1, 5000) i;
INSERT INTO rb_maps
SELECT i,
       'k_' || ((i - 1) % 10)::text,
       'a_' || (((i - 1) / 10) % 100)::text,
       'x_' || ((i - 1) / 1000)::text,
       'out_a_' || (i % 20)::text,
       'out_x_' || (i % 5)::text
FROM generate_series(1, 50000) i;

INSERT INTO rb_facts
SELECT i,
       1 + ((i - 1) % 2000),
       DATE '2025-01-01',
       NULL,
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object(
                   'k1', CASE WHEN (1 + ((i - 1) % 2000)) = 2000 THEN 'a_1' ELSE 'a_2' END,
                   'k2', 'x_0',
                   'tag', CASE WHEN i % 2 = 0 THEN 'p' ELSE 'q' END,
                   'val', (i % 10) + 1
               )
           )
       )
FROM generate_series(1, 8192) i;

VACUUM (FREEZE, ANALYZE) rb_ents, rb_maps, rb_facts;

CREATE INDEX rb_facts_col ON rb_facts USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (key_order = 'ts, id',
      paths = 'doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
      preagg = 'off');

SELECT $$entity_id -> rb_ents(entity_id, kind) | rb_maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 IS NOT NULL$$ AS lkp \gset

CREATE INDEX rb_preagg ON rb_facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.items', dims = 'out_k1, out_k2',
      measures = 'avg(val), count(val)',
      granularity = 'granule', list_lookup = :'lkp', refresh = 'manual')
WHERE deleted_at IS NULL;

SELECT sift.maintain('rb_preagg');

CREATE TEMP TABLE rb_metrics (base_rescan_hits bigint, maps_remap_hits bigint);

-- Baseline: 1-row facts DELETE (base granule rescan with batched entity prefetch).
DELETE FROM rb_facts WHERE id = 1;
VACUUM (FREEZE) rb_facts;
SELECT sift.maintain('rb_facts_col');

DO $$
DECLARE
    p json;
    hits bigint;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT sift.maintain(''rb_preagg'')' INTO p;
    hits := (p->0->'Plan'->>'Shared Hit Blocks')::bigint + (p->0->'Plan'->>'Shared Read Blocks')::bigint;
    INSERT INTO rb_metrics VALUES (hits, 0);
END $$;

-- 1-row maps UPDATE (raw_cube_remap on 1 granule, 0 base rows rescanned).
UPDATE rb_maps SET out_k1 = 'out_alpha' WHERE kind = 'k_0' AND k1 = 'a_1' AND k2 = 'x_0';

DO $$
DECLARE
    p json;
    hits bigint;
    rescanned bigint;
    diff_cnt bigint;
BEGIN
    PERFORM sift.stats_reset();
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT sift.maintain(''rb_preagg'')' INTO p;
    hits := (p->0->'Plan'->>'Shared Hit Blocks')::bigint + (p->0->'Plan'->>'Shared Read Blocks')::bigint;
    SELECT coalesce(value, 0) INTO rescanned FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
    IF rescanned <> 0 THEN
        RAISE EXCEPTION 'expected 0 base_rows_rescanned for raw_cube_remap, got %', rescanned;
    END IF;
    UPDATE rb_metrics SET maps_remap_hits = hits;

    CREATE TEMP TABLE rb_on AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM rb_facts f
    JOIN rb_ents e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN rb_maps m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
    GROUP BY 1;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    CREATE TEMP TABLE rb_off AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM rb_facts f
    JOIN rb_ents e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN rb_maps m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
    GROUP BY 1;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM rb_on EXCEPT ALL SELECT * FROM rb_off)
        UNION ALL
        (SELECT * FROM rb_off EXCEPT ALL SELECT * FROM rb_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch after maps remap: % rows', diff_cnt;
    END IF;
END $$;

-- 1-row maps flip-flop (0 dirty granules after refs_match, 0 base rows rescanned).
UPDATE rb_maps SET out_k1 = 'out_v2' WHERE kind = 'k_0' AND k1 = 'a_1' AND k2 = 'x_0';
UPDATE rb_maps SET out_k1 = 'out_alpha' WHERE kind = 'k_0' AND k1 = 'a_1' AND k2 = 'x_0';

DO $$
DECLARE
    p json;
    flip_hits bigint;
    base_hits bigint;
    remap_hits bigint;
    rescanned bigint;
    diff_cnt bigint;
BEGIN
    PERFORM sift.stats_reset();
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT sift.maintain(''rb_preagg'')' INTO p;
    flip_hits := (p->0->'Plan'->>'Shared Hit Blocks')::bigint + (p->0->'Plan'->>'Shared Read Blocks')::bigint;
    SELECT coalesce(value, 0) INTO rescanned FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
    IF rescanned <> 0 THEN
        RAISE EXCEPTION 'expected 0 base_rows_rescanned on flip-flop, got %', rescanned;
    END IF;

    SELECT base_rescan_hits, maps_remap_hits INTO base_hits, remap_hits FROM rb_metrics;

    DROP TABLE IF EXISTS rb_on, rb_off;
    CREATE TEMP TABLE rb_on AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM rb_facts f
    JOIN rb_ents e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN rb_maps m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
    GROUP BY 1;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    CREATE TEMP TABLE rb_off AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM rb_facts f
    JOIN rb_ents e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN rb_maps m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
    GROUP BY 1;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM rb_on EXCEPT ALL SELECT * FROM rb_off)
        UNION ALL
        (SELECT * FROM rb_off EXCEPT ALL SELECT * FROM rb_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch after flip-flop: % rows', diff_cnt;
    END IF;

    IF remap_hits > base_hits * 2 + 200 OR flip_hits > base_hits * 2 + 200 THEN
        RAISE EXCEPTION 'unbatched entity probes amplified buffer hits: maps_remap_hits=%, maps_flip_hits=% vs base_rescan_hits=% (limit <= %)',
            remap_hits, flip_hits, base_hits, base_hits * 2 + 200;
    END IF;
END $$;

DROP TABLE rb_facts, rb_ents, rb_maps CASCADE;
DROP EXTENSION pg_sift;
