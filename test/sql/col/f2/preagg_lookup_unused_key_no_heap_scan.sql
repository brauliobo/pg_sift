\set ON_ERROR_STOP 1
-- Regression test: a lookup change touching only an unused key does not scan
-- the full lookup heap during refresh planning, while a used-key change still
-- re-plans with full parity.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;

CREATE TABLE uk_ents (entity_id int PRIMARY KEY, kind text COLLATE "C" NOT NULL);
CREATE TABLE uk_maps (
    id int PRIMARY KEY,
    kind text COLLATE "C" NOT NULL,
    k1 text COLLATE "C" NOT NULL,
    k2 text COLLATE "C" NOT NULL,
    out_k1 text COLLATE "C",
    out_k2 text COLLATE "C"
);
-- No composite btree on (kind, k1, k2): 50,000 rows (~417 heap pages <= 1024).
CREATE INDEX uk_ents_j ON uk_ents USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX uk_maps_j ON uk_maps USING sift_col (id) WITH (track_changes = 'id');

CREATE TABLE uk_facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO uk_ents SELECT i, 'k_' || (i % 10)::text FROM generate_series(1, 5000) i;
INSERT INTO uk_maps
SELECT i,
       'k_' || ((i - 1) % 10)::text,
       'a_' || (((i - 1) / 10) % 100)::text,
       'x_' || ((i - 1) / 1000)::text,
       'out_a_' || (i % 20)::text,
       'out_x_' || (i % 5)::text
FROM generate_series(1, 50000) i;

INSERT INTO uk_facts
SELECT (b - 1) * 50 + i,
       1 + (i % 200),
       DATE '2024-01-01' + b,
       NULL,
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'a_' || (b % 20)::text, 'k2', 'x_0', 'tag', CASE WHEN i % 2 = 0 THEN 'p' ELSE 'q' END, 'val', (i % 10) + 1)
           )
       )
FROM generate_series(1, 20) b, generate_series(1, 50) i;

VACUUM (FREEZE, ANALYZE) uk_ents, uk_maps, uk_facts;

CREATE INDEX uk_facts_col ON uk_facts USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (key_order = 'ts, id',
      time_slice = 'day',
      paths = 'doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
      preagg = 'off');

SELECT $$entity_id -> uk_ents(entity_id, kind) | uk_maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 IS NOT NULL$$ AS lkp \gset

CREATE INDEX uk_preagg_lk ON uk_facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.items', dims = 'out_k1, out_k2',
      measures = 'avg(val), count(val), per_fact',
      element_enum = 'tag', granularity = 'granule', list_lookup = :'lkp', refresh = 'manual')
WHERE deleted_at IS NULL;

SELECT (sift.maintain('uk_preagg_lk')).status AS warm;

-- Case A: 1-row UPDATE of an unused maps key (x_49 matches 0 facts).
UPDATE uk_maps SET out_k1 = 'out_unused_change' WHERE id = 49999;

DO $$
DECLARE
    maps_pages bigint;
    p json;
    hits bigint;
    rescanned bigint;
BEGIN
    maps_pages := pg_relation_size('uk_maps') / 8192;
    PERFORM sift.stats_reset();
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT sift.maintain(''uk_preagg_lk'')' INTO p;
    hits := (p->0->'Plan'->>'Shared Hit Blocks')::bigint + (p->0->'Plan'->>'Shared Read Blocks')::bigint;
    SELECT coalesce(value, 0) INTO rescanned FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';

    IF rescanned <> 0 THEN
        RAISE EXCEPTION 'expected 0 base_rows_rescanned on unused maps update, got %', rescanned;
    END IF;
    IF hits >= maps_pages THEN
        RAISE EXCEPTION 'plan scanned lookup heap on unused maps update: hits=% >= maps_pages=%', hits, maps_pages;
    END IF;
END $$;

-- Case B: 1-row INSERT of an unused entity (maps completely untouched).
INSERT INTO uk_ents VALUES (99999, 'k_0');

DO $$
DECLARE
    maps_pages bigint;
    p json;
    hits bigint;
    rescanned bigint;
BEGIN
    maps_pages := pg_relation_size('uk_maps') / 8192;
    PERFORM sift.stats_reset();
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT sift.maintain(''uk_preagg_lk'')' INTO p;
    hits := (p->0->'Plan'->>'Shared Hit Blocks')::bigint + (p->0->'Plan'->>'Shared Read Blocks')::bigint;
    SELECT coalesce(value, 0) INTO rescanned FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';

    IF rescanned <> 0 THEN
        RAISE EXCEPTION 'expected 0 base_rows_rescanned on unused ents insert, got %', rescanned;
    END IF;
    IF hits >= maps_pages THEN
        RAISE EXCEPTION 'plan scanned lookup heap on unused ents insert: hits=% >= maps_pages=%', hits, maps_pages;
    END IF;
END $$;

-- Case C: a used-key update must still re-plan with bidirectional parity.
UPDATE uk_maps SET out_k1 = 'out_used_change' WHERE id = 1;
SELECT (sift.maintain('uk_preagg_lk')).status AS after_used_upd;

DO $$
DECLARE
    diff_cnt bigint;
BEGIN
    CREATE TEMP TABLE uk_on AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM uk_facts f
    JOIN uk_ents e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN uk_maps m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
    GROUP BY 1;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    CREATE TEMP TABLE uk_off AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM uk_facts f
    JOIN uk_ents e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN uk_maps m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
    GROUP BY 1;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM uk_on EXCEPT ALL SELECT * FROM uk_off)
        UNION ALL
        (SELECT * FROM uk_off EXCEPT ALL SELECT * FROM uk_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch after used maps update: % rows', diff_cnt;
    END IF;
END $$;

DROP TABLE uk_facts, uk_ents, uk_maps CASCADE;
DROP EXTENSION pg_sift;
