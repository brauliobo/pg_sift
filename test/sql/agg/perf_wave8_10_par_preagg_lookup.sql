-- Wave 2B: Parallel CREATE INDEX / REINDEX on a granule-level sift_preagg with list_lookup.
-- Reproduces the parallel build ledger-record under-allocation crash when a base sift_col
-- has >= 2 parts (multiple granules) and a derived granularity='granule' sift_preagg uses list_lookup.
CREATE EXTENSION IF NOT EXISTS pg_sift;

DROP SCHEMA IF EXISTS sift_pw8_10 CASCADE;
CREATE SCHEMA sift_pw8_10;
SET search_path = sift_pw8_10, public;

CREATE UNLOGGED TABLE dim_entity (
    id   int4 PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO dim_entity SELECT g, CASE WHEN g % 2 = 0 THEN 'type_a' ELSE 'type_b' END FROM generate_series(1, 20) g;

CREATE UNLOGGED TABLE dim_rules (
    id      int4 PRIMARY KEY,
    kind    text NOT NULL,
    raw_k1  text NOT NULL,
    raw_k2  text NOT NULL,
    map_k1  text NOT NULL,
    map_k2  text NOT NULL,
    tags    int4[] NOT NULL DEFAULT '{}'
);
INSERT INTO dim_rules
SELECT row_number() OVER (), k, 'c' || c, 's' || s, 'mc' || c, 'ms' || s, '{}'::int4[]
FROM unnest(ARRAY['type_a', 'type_b']) k,
     generate_series(1, 6) c,
     generate_series(1, 4) s;
CREATE INDEX dim_rules_lookup_idx ON dim_rules (kind, raw_k1, raw_k2)
    WHERE COALESCE(tags, '{}'::int4[]) = '{}'::int4[] AND map_k1 IS NOT NULL;
CREATE INDEX dim_entity_col ON dim_entity USING sift_col (id, kind) WITH (track_changes = 'id');
CREATE INDEX dim_rules_col ON dim_rules USING sift_col (id) WITH (track_changes = 'id');

CREATE UNLOGGED TABLE facts (
    id         int4 PRIMARY KEY,
    entity_id  int4 NOT NULL,
    event_date date NOT NULL,
    payload    jsonb NOT NULL,
    deleted_at timestamptz
);

INSERT INTO facts
SELECT g,
       (g % 20) + 1,
       DATE '2025-01-01' + (g % 90),
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'c' || ((g % 6) + 1), 'k2', 's' || ((g % 4) + 1), 'tag', CASE WHEN g % 3 = 0 THEN 'pos' ELSE 'neg' END, 'val', ((g % 10) + 1)::float8),
               jsonb_build_object('k1', 'c' || (((g + 1) % 6) + 1), 'k2', 's' || (((g + 1) % 4) + 1), 'tag', 'pos', 'val', (((g + 2) % 10) + 1)::float8)
           )
       ),
       NULL
FROM generate_series(1, 16384) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, payload, deleted_at)
    WITH (
        key_order = 'entity_id, event_date',
        paths = 'payload.mapped astext, payload.items[]{k1 astext, k2 astext, tag astext, val float8}',
        preagg = 'basic'
    );

-- Second batch creates a second part so n > 1 parts exist for parallel derived build.
INSERT INTO facts
SELECT g,
       (g % 20) + 1,
       DATE '2025-04-01' + (g % 90),
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'c' || ((g % 6) + 1), 'k2', 's' || ((g % 4) + 1), 'tag', 'neg', 'val', ((g % 10) + 1)::float8)
           )
       ),
       NULL
FROM generate_series(16385, 24576) g;
SELECT sift.maintain('sift_pw8_10.facts_col') IS NOT NULL AS base_maintained;

SET max_parallel_maintenance_workers = 2;
SET min_parallel_table_scan_size = 0;

CREATE INDEX facts_items_preagg ON facts
    USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
    WITH (
        base         = 'facts_col',
        unnest       = 'payload.items',
        dims         = 'map_k1, map_k2',
        measures     = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
        element_enum = 'tag',
        list_lookup  = 'entity_id -> sift_pw8_10.dim_entity(id, kind) | sift_pw8_10.dim_rules(kind, raw_k1=k1, raw_k2=k2) -> (map_k1, map_k2) where COALESCE(tags, ''{}''::int4[]) = ''{}''::int4[] AND map_k1 IS NOT NULL bypass payload.mapped',
        granularity  = 'granule'
    )
    WHERE deleted_at IS NULL;

REINDEX INDEX facts_items_preagg;

SELECT count(*) = 0 AS zero_bad_checks
FROM sift.check('sift_pw8_10.facts_items_preagg');

DROP SCHEMA sift_pw8_10 CASCADE;
