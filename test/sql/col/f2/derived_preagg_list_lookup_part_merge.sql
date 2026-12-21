-- Regression test: merge_lookup_parts() must classify each granule
-- individually for granularity = 'part' list_lookup preaggs so a 1-row
-- update in granule 0 rescans at most one granule (<= 8192 rows) instead
-- of falling back to a full-part rescan.
\set ON_ERROR_STOP 1
\pset pager off

CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

DROP TABLE IF EXISTS facts_lk_part, ents_lk_part, maps_lk_part CASCADE;
CREATE TABLE ents_lk_part (entity_id int PRIMARY KEY, kind text COLLATE "C" NOT NULL);
CREATE TABLE maps_lk_part (
    id int PRIMARY KEY,
    kind text COLLATE "C" NOT NULL,
    k1 text COLLATE "C" NOT NULL,
    k2 text COLLATE "C" NOT NULL,
    out_k1 text COLLATE "C",
    out_k2 text COLLATE "C"
);
CREATE INDEX maps_lk_part_key ON maps_lk_part (kind, k1, k2);
CREATE INDEX ents_lk_part_j ON ents_lk_part USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX maps_lk_part_j ON maps_lk_part USING sift_col (id) WITH (track_changes = 'id');

CREATE TABLE facts_lk_part (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO ents_lk_part SELECT i, 'k_' || (i % 4)::text FROM generate_series(1, 20) i;
INSERT INTO maps_lk_part VALUES
    (1, 'k_0', 'a', 'x', 'out_a', 'out_x'),
    (2, 'k_1', 'a', 'x', 'out_a', 'out_x'),
    (3, 'k_2', 'a', 'x', 'out_a', 'out_x'),
    (4, 'k_3', 'a', 'x', 'out_a', 'out_x');

-- 4 granules (32,768 rows at 8,192 rows/granule).
INSERT INTO facts_lk_part
SELECT i,
       1 + (i % 20),
       DATE '2025-01-01' + ((i / 8192) * 31),
       NULL,
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'a', 'k2', 'x', 'tag', CASE WHEN i % 2 = 0 THEN 'p' ELSE 'q' END, 'val', (i % 10) + 1)
           )
       )
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) ents_lk_part, maps_lk_part, facts_lk_part;

CREATE INDEX facts_lk_part_col ON facts_lk_part USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (key_order = 'ts, id',
      paths = 'doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
      preagg = 'off');

SELECT $$entity_id -> ents_lk_part(entity_id, kind) | maps_lk_part(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 IS NOT NULL$$ AS lkp \gset

CREATE INDEX pa_lk_gran ON facts_lk_part USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.items', dims = 'out_k1, out_k2',
      measures = 'avg(val), count(val), buckets(val, 6, 8), per_fact',
      element_enum = 'tag', granularity = 'granule', list_lookup = :'lkp', refresh = 'manual')
WHERE deleted_at IS NULL;

CREATE INDEX pa_lk_part ON facts_lk_part USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.items', dims = 'out_k1, out_k2',
      measures = 'avg(val), count(val), buckets(val, 6, 8), per_fact',
      element_enum = 'tag', granularity = 'part', list_lookup = :'lkp', refresh = 'manual')
WHERE deleted_at IS NULL;

-- Update 1 single row in granule 0 ONLY (id = 100); granules 1..3 untouched.
UPDATE facts_lk_part SET doc = jsonb_set(doc, '{items,0,val}', '9'::jsonb) WHERE id = 100;
VACUUM (FREEZE) facts_lk_part;

DO $$
DECLARE
    gran_rescanned bigint;
    part_rescanned bigint;
    chk_cnt bigint;
BEGIN
    PERFORM sift.stats_reset();
    PERFORM sift.maintain('pa_lk_gran');
    SELECT coalesce(value, 0) INTO gran_rescanned
    FROM sift.stats(local => true)
    WHERE name = 'base_rows_rescanned';

    PERFORM sift.stats_reset();
    PERFORM sift.maintain('pa_lk_part');
    SELECT coalesce(value, 0) INTO part_rescanned
    FROM sift.stats(local => true)
    WHERE name = 'base_rows_rescanned';

    SELECT count(*) INTO chk_cnt FROM sift.check('pa_lk_part');
    IF chk_cnt <> 0 THEN
        RAISE EXCEPTION 'sift.check(pa_lk_part) failed with % issues', chk_cnt;
    END IF;

    IF gran_rescanned > 8192 THEN
        RAISE EXCEPTION 'unexpected gran_rescanned=% (expected <= 8192)', gran_rescanned;
    END IF;
    IF part_rescanned > 8192 THEN
        RAISE EXCEPTION 'part list_lookup rescanned too many rows: part_rescanned=% vs gran_rescanned=% (expected <= 8192)',
            part_rescanned, gran_rescanned;
    END IF;
END $$;

DROP TABLE facts_lk_part, ents_lk_part, maps_lk_part CASCADE;
DROP EXTENSION pg_sift;
