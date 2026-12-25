-- Deleting rows already excluded by a partial preagg's WHERE predicate must
-- carry the payload zero-copy for granule-grain and list_lookup preaggs
-- instead of rescanning granules and re-probing lookup tables.
-- Deleting a row that passes the predicate must still rebuild the granule.

CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE ents_edc (entity_id int PRIMARY KEY, kind text COLLATE "C" NOT NULL);
CREATE TABLE maps_edc (
    id int PRIMARY KEY,
    kind text COLLATE "C" NOT NULL,
    k1 text COLLATE "C" NOT NULL,
    k2 text COLLATE "C" NOT NULL,
    out_k1 text COLLATE "C",
    out_k2 text COLLATE "C"
);
CREATE UNIQUE INDEX maps_edc_key ON maps_edc (kind, k1, k2);
CREATE INDEX ents_edc_j ON ents_edc USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX maps_edc_j ON maps_edc USING sift_col (id) WITH (track_changes = 'id');

CREATE TABLE facts_edc (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO ents_edc SELECT i, 'k_' || ((i - 1) % 10)::text FROM generate_series(1, 10) i;
INSERT INTO maps_edc
SELECT i,
       'k_' || ((i - 1) % 10)::text,
       'a_' || (((i - 1) / 10) % 200)::text,
       'x_' || ((i - 1) / 2000)::text,
       'out_a_' || (i % 20)::text,
       'out_x_' || (i % 5)::text
FROM generate_series(1, 20000) i;

-- 2 granules (16,384 rows): id=100 (granule 0) and id=10000 (granule 1)
-- are already excluded by WHERE deleted_at IS NULL.
INSERT INTO facts_edc
SELECT i,
       1 + ((i - 1) % 10),
       DATE '2025-01-01' + ((i - 1) / 8192),
       CASE WHEN i IN (100, 10000) THEN TIMESTAMP '2025-01-05 00:00:00' ELSE NULL END,
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'a_' || (((i - 1) / 10) % 200)::text, 'k2', 'x_0', 'tag', 'p', 'val', (i % 10) + 1)
           ),
           'm', jsonb_build_object('s1', (i % 10) + 1)
       )
FROM generate_series(1, 16384) i;

VACUUM (FREEZE, ANALYZE) ents_edc, maps_edc, facts_edc;

CREATE INDEX facts_edc_col ON facts_edc USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (key_order = 'ts, id',
      paths = 'doc.items[]{k1 astext, k2 astext, tag astext, val float8}, doc.m.* float8',
      preagg = 'off');

SELECT $$entity_id -> ents_edc(entity_id, kind) | maps_edc(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 IS NOT NULL$$ AS lkp \gset

CREATE INDEX preagg_map_part_edc ON facts_edc USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.m.*', measures = 'avg(value), count(value)', granularity = 'part', refresh = 'manual')
WHERE deleted_at IS NULL;

CREATE INDEX preagg_map_gran_edc ON facts_edc USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.m.*', measures = 'avg(value), count(value)', granularity = 'granule', refresh = 'manual')
WHERE deleted_at IS NULL;

CREATE INDEX preagg_lk_gran_edc ON facts_edc USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.items', dims = 'out_k1, out_k2',
      measures = 'avg(val), count(val)',
      granularity = 'granule', list_lookup = :'lkp', refresh = 'manual')
WHERE deleted_at IS NULL;

SELECT sift.maintain('preagg_map_part_edc') IS NOT NULL AS ok_init_mp;
SELECT sift.maintain('preagg_map_gran_edc') IS NOT NULL AS ok_init_mg;
SELECT sift.maintain('preagg_lk_gran_edc') IS NOT NULL AS ok_init_lg;

-- Purge only the 2 already-excluded rows.
DELETE FROM facts_edc WHERE id IN (100, 10000);
VACUUM (FREEZE) facts_edc;
SELECT sift.maintain('facts_edc_col') IS NOT NULL AS ok_col_excluded;

DO $$
DECLARE
    p_mp json;
    p_mg json;
    p_lg json;
    mp_wal bigint;
    mg_wal bigint;
    lg_wal bigint;
    mp_hits bigint;
    mg_hits bigint;
    lg_hits bigint;
    mp_rescan bigint;
    mg_rescan bigint;
    lg_rescan bigint;
    diff_cnt bigint;
BEGIN
    PERFORM sift.stats_reset();
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, WAL, FORMAT JSON) SELECT sift.maintain(''preagg_map_part_edc'')' INTO p_mp;
    SELECT coalesce(value, 0) INTO mp_rescan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';

    PERFORM sift.stats_reset();
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, WAL, FORMAT JSON) SELECT sift.maintain(''preagg_map_gran_edc'')' INTO p_mg;
    SELECT coalesce(value, 0) INTO mg_rescan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';

    PERFORM sift.stats_reset();
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, WAL, FORMAT JSON) SELECT sift.maintain(''preagg_lk_gran_edc'')' INTO p_lg;
    SELECT coalesce(value, 0) INTO lg_rescan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';

    mp_wal  := (p_mp->0->'Plan'->>'WAL Bytes')::bigint;
    mg_wal  := (p_mg->0->'Plan'->>'WAL Bytes')::bigint;
    lg_wal  := (p_lg->0->'Plan'->>'WAL Bytes')::bigint;
    mp_hits := (p_mp->0->'Plan'->>'Shared Hit Blocks')::bigint + (p_mp->0->'Plan'->>'Shared Read Blocks')::bigint;
    mg_hits := (p_mg->0->'Plan'->>'Shared Hit Blocks')::bigint + (p_mg->0->'Plan'->>'Shared Read Blocks')::bigint;
    lg_hits := (p_lg->0->'Plan'->>'Shared Hit Blocks')::bigint + (p_lg->0->'Plan'->>'Shared Read Blocks')::bigint;

    IF mp_rescan <> 0 OR mg_rescan <> 0 OR lg_rescan <> 0 THEN
        RAISE EXCEPTION 'excluded-row purge rescanned rows: map_part=%, map_gran=%, lk_gran=%',
            mp_rescan, mg_rescan, lg_rescan;
    END IF;
    IF mg_hits > mp_hits * 4 + 200 OR mg_wal > mp_wal * 4 + 8192 THEN
        RAISE EXCEPTION 'excluded-row purge rewrote map_gran: map_gran(wal=%, hits=%) vs map_part(wal=%, hits=%)',
            mg_wal, mg_hits, mp_wal, mp_hits;
    END IF;
    IF lg_hits > mp_hits * 4 + 200 OR lg_wal > mp_wal * 4 + 8192 THEN
        RAISE EXCEPTION 'excluded-row purge rewrote lk_gran: lk_gran(wal=%, hits=%) vs map_part(wal=%, hits=%)',
            lg_wal, lg_hits, mp_wal, mp_hits;
    END IF;

    CREATE TEMP TABLE par_on AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM facts_edc f
    JOIN ents_edc e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN maps_edc m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
    GROUP BY 1;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    CREATE TEMP TABLE par_off AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM facts_edc f
    JOIN ents_edc e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN maps_edc m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
    GROUP BY 1;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM par_on EXCEPT ALL SELECT * FROM par_off)
        UNION ALL
        (SELECT * FROM par_off EXCEPT ALL SELECT * FROM par_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch after excluded-row purge: % rows', diff_cnt;
    END IF;
    DROP TABLE par_on, par_off;
END $$;

-- Now delete a row that PASSES WHERE deleted_at IS NULL (in granule 0).
-- The granule must rebuild and stay in parity.
DELETE FROM facts_edc WHERE id = 101;
VACUUM (FREEZE) facts_edc;
SELECT sift.maintain('facts_edc_col') IS NOT NULL AS ok_col_included;
SELECT sift.maintain('preagg_map_part_edc') IS NOT NULL AS ok_inc_mp;
SELECT sift.maintain('preagg_map_gran_edc') IS NOT NULL AS ok_inc_mg;
SELECT sift.maintain('preagg_lk_gran_edc') IS NOT NULL AS ok_inc_lg;

DO $$
DECLARE
    diff_cnt bigint;
BEGIN
    CREATE TEMP TABLE par_on AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM facts_edc f
    JOIN ents_edc e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN maps_edc m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
    GROUP BY 1;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    CREATE TEMP TABLE par_off AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM facts_edc f
    JOIN ents_edc e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN maps_edc m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
    GROUP BY 1;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM par_on EXCEPT ALL SELECT * FROM par_off)
        UNION ALL
        (SELECT * FROM par_off EXCEPT ALL SELECT * FROM par_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch after included-row delete: % rows', diff_cnt;
    END IF;
    DROP TABLE par_on, par_off;
END $$;

DROP TABLE facts_edc, ents_edc, maps_edc CASCADE;
DROP EXTENSION pg_sift;
