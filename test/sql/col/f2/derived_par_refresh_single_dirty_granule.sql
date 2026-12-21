\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE ents_p1 (entity_id int PRIMARY KEY, kind text COLLATE "C" NOT NULL);
CREATE TABLE maps_p1 (
    id int PRIMARY KEY,
    kind text COLLATE "C" NOT NULL,
    k1 text COLLATE "C" NOT NULL,
    k2 text COLLATE "C" NOT NULL,
    out_k1 text COLLATE "C",
    out_k2 text COLLATE "C"
);
CREATE UNIQUE INDEX maps_p1_key ON maps_p1 (kind, k1, k2);
CREATE INDEX ents_p1_j ON ents_p1 USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX maps_p1_j ON maps_p1 USING sift_col (id) WITH (track_changes = 'id');

CREATE TABLE facts_p1 (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO ents_p1 SELECT i, 'k_' || (i % 10)::text FROM generate_series(1, 200) i;
INSERT INTO maps_p1
SELECT i, 'k_' || ((i - 1) % 10)::text, 'a_' || (((i - 1) / 10) % 20)::text, 'x_0',
       'out_a_' || (i % 10)::text, 'out_x_' || (i % 4)::text
FROM generate_series(1, 200) i;

INSERT INTO facts_p1
SELECT i,
       1 + (i % 200),
       DATE '2025-01-01' + ((i - 1) / 4096),
       NULL,
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'a_' || (i % 20)::text, 'k2', 'x_0', 'tag', CASE WHEN i % 2 = 0 THEN 'p' ELSE 'q' END, 'val', (i % 10) + 1)
           ),
           'm', jsonb_build_object('s1', (i % 10) + 1, 's2', (i % 5) + 1)
       )
FROM generate_series(1, 32768) i;

VACUUM (FREEZE, ANALYZE) ents_p1, maps_p1, facts_p1;

SET max_parallel_maintenance_workers = 0;
CREATE INDEX facts_p1_col ON facts_p1 USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (key_order = 'ts, id',
      paths = 'doc.items[]{k1 astext, k2 astext, tag astext, val float8}, doc.m.* float8',
      preagg = 'off');

SELECT $$entity_id -> ents_p1(entity_id, kind) | maps_p1(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 IS NOT NULL$$ AS lkp \gset

CREATE INDEX preagg_map_s_p1 ON facts_p1 USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.m.*', measures = 'avg(value), count(value)', granularity = 'granule', refresh = 'manual')
WHERE deleted_at IS NULL;

CREATE INDEX preagg_map_p_p1 ON facts_p1 USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.m.*', measures = 'avg(value), count(value)', granularity = 'granule', refresh = 'manual')
WHERE deleted_at IS NULL;

CREATE INDEX preagg_lk_s_p1 ON facts_p1 USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.items', dims = 'out_k1, out_k2',
      measures = 'avg(val), count(val), per_fact',
      element_enum = 'tag', granularity = 'granule', list_lookup = :'lkp', refresh = 'manual')
WHERE deleted_at IS NULL;

CREATE INDEX preagg_lk_p_p1 ON facts_p1 USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.items', dims = 'out_k1, out_k2',
      measures = 'avg(val), count(val), per_fact',
      element_enum = 'tag', granularity = 'granule', list_lookup = :'lkp', refresh = 'manual')
WHERE deleted_at IS NULL;

DELETE FROM facts_p1 WHERE id = 10;
VACUUM (FREEZE) facts_p1;
SELECT sift.maintain('facts_p1_col') IS NOT NULL;

DO $$
DECLARE
    p_ms json;
    p_mp json;
    p_ls json;
    p_lp json;
    ms_hits bigint;
    mp_hits bigint;
    ls_hits bigint;
    lp_hits bigint;
    ms_wal bigint;
    mp_wal bigint;
    ls_wal bigint;
    lp_wal bigint;
    diff_cnt bigint;
BEGIN
    SET LOCAL max_parallel_maintenance_workers = 0;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, WAL, FORMAT JSON) SELECT sift.maintain(''preagg_map_s_p1'')' INTO p_ms;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, WAL, FORMAT JSON) SELECT sift.maintain(''preagg_lk_s_p1'')' INTO p_ls;

    SET LOCAL max_parallel_maintenance_workers = 2;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, WAL, FORMAT JSON) SELECT sift.maintain(''preagg_map_p_p1'')' INTO p_mp;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, WAL, FORMAT JSON) SELECT sift.maintain(''preagg_lk_p_p1'')' INTO p_lp;
    SET LOCAL max_parallel_maintenance_workers = 0;

    ms_hits := (p_ms->0->'Plan'->>'Shared Hit Blocks')::bigint + (p_ms->0->'Plan'->>'Shared Read Blocks')::bigint;
    mp_hits := (p_mp->0->'Plan'->>'Shared Hit Blocks')::bigint + (p_mp->0->'Plan'->>'Shared Read Blocks')::bigint;
    ls_hits := (p_ls->0->'Plan'->>'Shared Hit Blocks')::bigint + (p_ls->0->'Plan'->>'Shared Read Blocks')::bigint;
    lp_hits := (p_lp->0->'Plan'->>'Shared Hit Blocks')::bigint + (p_lp->0->'Plan'->>'Shared Read Blocks')::bigint;

    ms_wal := (p_ms->0->'Plan'->>'WAL Bytes')::bigint;
    mp_wal := (p_mp->0->'Plan'->>'WAL Bytes')::bigint;
    ls_wal := (p_ls->0->'Plan'->>'WAL Bytes')::bigint;
    lp_wal := (p_lp->0->'Plan'->>'WAL Bytes')::bigint;

    CREATE TEMP TABLE par_on ON COMMIT DROP AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM facts_p1 f
    JOIN ents_p1 e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN maps_p1 m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
    GROUP BY 1;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    CREATE TEMP TABLE par_off ON COMMIT DROP AS
    SELECT m.out_k1, count(*) AS cnt, round(avg((it->>'val')::float8)::numeric, 6) AS avg_v
    FROM facts_p1 f
    JOIN ents_p1 e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    JOIN maps_p1 m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2' AND m.out_k1 IS NOT NULL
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
        RAISE EXCEPTION 'parity mismatch after refresh: % rows', diff_cnt;
    END IF;

    IF mp_hits > ms_hits + 40 OR lp_hits > ls_hits + 40 OR mp_wal > ms_wal + 32 OR lp_wal > ls_wal + 32 THEN
        RAISE EXCEPTION 'parallel refresh spawned workers on clean granules for 1 dirty granule: map hits % vs % (WAL % vs %), lk hits % vs % (WAL % vs %)',
            mp_hits, ms_hits, mp_wal, ms_wal, lp_hits, ls_hits, lp_wal, ls_wal;
    END IF;
END $$;

DROP TABLE facts_p1, ents_p1, maps_p1 CASCADE;
DROP EXTENSION pg_sift CASCADE;
