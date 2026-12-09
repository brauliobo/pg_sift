-- Deterministic synthetic OLAP fixture for f2-perf-gate (~96k fact rows + 32k quotes).
-- Strictly generic OLAP vocabulary only.
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET TimeZone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

DROP TABLE IF EXISTS facts, quotes, key_mappings, dims, entity_groups, entities CASCADE;

-- 1. Dimensions & key mappings
CREATE TABLE dims (
    dim1_id int PRIMARY KEY,
    code    text NOT NULL,
    attr1   text NOT NULL,
    kind    text NOT NULL,
    label   text NOT NULL,
    doc     jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO dims
SELECT d,
       'D' || lpad(d::text, 3, '0'),
       (ARRAY['Café', 'CAFÉ', 'Über', 'über', 'Naïve', 'Résumé'])[1 + (d % 6)] || '-' || d,
       'd' || (1 + (d % 6)),
       'dim_label_' || (1 + (d % 12)),
       jsonb_build_object('tier', 'tier_' || (1 + (d % 3)), 'priority', d % 5)
FROM generate_series(1, 48) d;

CREATE TABLE key_mappings (
    dim1_id int NOT NULL,
    code    text NOT NULL,
    label   text NOT NULL,
    kind    text NOT NULL,
    PRIMARY KEY (dim1_id, code)
) WITH (autovacuum_enabled = false);

INSERT INTO key_mappings
SELECT d,
       c,
       'mapped_' || c || '_' || (1 + (d % 4)),
       'mk' || (1 + (d % 3))
FROM generate_series(1, 48) d,
     unnest(ARRAY['k0', 'k1', 'k2', 'k3', 'k4', 't0', 't1', 't2', 't3', 't4', 't5', 'latency', 'val']) c;

-- 2. Entities & multi-group scopes (sizes 1, 12, 80, 350 > BLOOM_MAX_PROBES=256, overlapping & soft-deleted)
CREATE TABLE entities (
    entity_id int PRIMARY KEY,
    dim1_id   int NOT NULL,
    code      text NOT NULL,
    attr1     text NOT NULL,
    mgr       text NOT NULL,
    active    bool NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO entities
SELECT e,
       1 + (e % 48),
       'E' || lpad(e::text, 4, '0'),
       (ARRAY['Café', 'CAFÉ', 'Über', 'über', 'Naïve', 'Résumé'])[1 + (e % 6)] || '-' || (e % 30),
       'mgr_' || (1 + (e % 24)),
       (e % 10) <> 0
FROM generate_series(1, 600) e;

CREATE TABLE entity_groups (
    entity_id  int NOT NULL,
    group_id   int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

CREATE UNIQUE INDEX entity_groups_active ON entity_groups (entity_id, group_id) WHERE deleted_at IS NULL;

-- Group 1: 1 member (entity 1)
INSERT INTO entity_groups VALUES (1, 1, NULL);
-- Group 2: 12 members (entities 2..13)
INSERT INTO entity_groups SELECT e, 2, NULL FROM generate_series(2, 13) e;
-- Group 3: 80 members (entities 14..93)
INSERT INTO entity_groups SELECT e, 3, NULL FROM generate_series(14, 93) e;
-- Group 4: 350 members (> BLOOM_MAX_PROBES=256; entities 94..443)
INSERT INTO entity_groups SELECT e, 4, NULL FROM generate_series(94, 443) e;
-- Overlapping groups 5..12 across entities 444..600 (primary) plus ~12% overlap across 1..600 (>=75% single-parent for clustering)
INSERT INTO entity_groups
SELECT e, 5 + (e % 8), NULL
FROM generate_series(444, 600) e
ON CONFLICT DO NOTHING;
INSERT INTO entity_groups
SELECT e, 13 + (e % 4), NULL
FROM generate_series(1, 600) e
WHERE e % 9 = 0
ON CONFLICT DO NOTHING;
-- Soft-deleted pairs (deleted_at IS NOT NULL) in groups 17..19 and extra soft-deleted rows in groups 3..5
INSERT INTO entity_groups
SELECT e, 17 + (e % 3), TIMESTAMPTZ '2025-06-01 00:00:00+00'
FROM generate_series(501, 560) e
ON CONFLICT DO NOTHING;
INSERT INTO entity_groups
SELECT 500 + k, 3, TIMESTAMPTZ '2025-06-01 00:00:00+00'
FROM generate_series(1, 10) k
ON CONFLICT DO NOTHING;

-- 3. Facts table (~91,200 base rows across 12 quarters + 4,800 L0 slab rows = 96,000 rows)
CREATE TABLE facts (
    id         bigint PRIMARY KEY,
    entity_id  int NOT NULL,
    dim1_id    int NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamptz,
    updated_at timestamptz NOT NULL,
    kind       text NOT NULL,
    attr1      text NOT NULL,
    code       text NOT NULL,
    status     smallint NOT NULL,
    amount     numeric(12,2) NOT NULL,
    score      float8 NOT NULL,
    qty        int NOT NULL,
    metrics    jsonb,
    items      jsonb,
    analysis   jsonb,
    tags       text[] NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 4);

-- 12 quarters (2023-Q1 .. 2025-Q4), 7,600 rows each = 91,200 base rows
INSERT INTO facts
SELECT i,
       1 + ((i * 7919) % 600),
       1 + (i % 48),
       DATE '2023-01-01' + (((i % 12) * 3) || ' months')::interval + ((i % 85) || ' days')::interval,
       CASE WHEN (i % 50) = 7 THEN TIMESTAMPTZ '2025-11-01 00:00:00+00' + ((i % 20) * INTERVAL '1 day') ELSE NULL END,
       TIMESTAMPTZ '2024-01-01 00:00:00+00' + (i * INTERVAL '60 seconds'),
       'k' || (i % 8),
       (ARRAY['Café', 'CAFÉ', 'Über', 'über', 'Naïve', 'Résumé'])[1 + (i % 6)],
       'C' || lpad(((i * 97) % 12000)::text, 5, '0'),
       (i % 10)::smallint,
       (((i * 104729) % 100000) / 100.0)::numeric(12,2),
       (((i * 31) % 1000) / 10.0)::float8,
       1 + (i % 20),
       -- JSONB metrics: numeric/string ambiguity ("10" vs "10.0" vs 10 vs 10.0), null, {}
       CASE (i % 16)
           WHEN 0 THEN NULL
           WHEN 1 THEN '{}'::jsonb
           WHEN 2 THEN '{"latency": null, "val": null}'::jsonb
           WHEN 3 THEN '{"latency": 10, "val": "10"}'::jsonb
           WHEN 4 THEN '{"latency": 10.0, "val": "10.0"}'::jsonb
           WHEN 5 THEN '{"latency": "10", "val": 10.0}'::jsonb
           ELSE jsonb_build_object('latency', ((i % 200) / 2.0), 'val', ((i % 20) * 1.0), 'tag', repeat('x', 80))
       END,
       -- JSONB items: [{"kind":null}], [{}], [], NULL, and normal arrays
       CASE (i % 17)
           WHEN 0 THEN NULL
           WHEN 1 THEN '[]'::jsonb
           WHEN 2 THEN '[{}]'::jsonb
           WHEN 3 THEN '[{"kind": null, "weight": 1.5}]'::jsonb
           ELSE jsonb_build_array(
               jsonb_build_object('kind', 'k' || (i % 5), 'weight', ((i % 20) + 1) * 0.5),
               jsonb_build_object('kind', 'k' || ((i + 2) % 5), 'weight', (((i * 3) % 15) + 1) * 0.5)
           )
       END,
       -- JSONB analysis: multi-tag per-fact two-level avg + edge arrays
       CASE (i % 13)
           WHEN 0 THEN NULL
           WHEN 1 THEN '{"flag": "ok", "tags": []}'::jsonb
           WHEN 2 THEN '{"flag": "ok", "tags": [{"kind": null}]}'::jsonb
           ELSE jsonb_build_object(
               'flag', CASE WHEN (i % 4) = 0 THEN 'ok' ELSE 'hold' END,
               'tags', jsonb_build_array(
                   jsonb_build_object('kind', 't' || (i % 6), 'score', ((i % 40) + 1) * 0.25),
                   jsonb_build_object('kind', 't' || ((i + 1) % 6), 'score', (((i * 5) % 40) + 1) * 0.25),
                   jsonb_build_object('kind', 't' || ((i + 3) % 6), 'score', (((i * 7) % 40) + 1) * 0.25)
               )
           )
       END,
       ARRAY['t' || (i % 6), 't' || ((i + 1) % 6)]
FROM generate_series(1::bigint, 91200::bigint) i;

VACUUM (FREEZE, ANALYZE) facts;
VACUUM (FREEZE, ANALYZE) entities, entity_groups, dims, key_mappings;

-- Build F2 scoped columnar index (with key_order = 'entity_id, event_date')
SET maintenance_work_mem = '2MB';
SET max_parallel_maintenance_workers = 4;
CREATE INDEX facts_col ON facts USING sift_col (
    id, entity_id, dim1_id, event_date, deleted_at, updated_at, kind, attr1, code, status, amount, score, qty, metrics, items, analysis
) WITH (
    key_order = 'entity_id, event_date',
    paths = 'metrics.latency float8, metrics.val astext, items[]{kind text, weight float8}, analysis.flag text, analysis.tags[]{kind text, score float8}',
    scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
    preagg = 'cube(kind: amount, score)',
    track_changes = 'ctid'
);
RESET maintenance_work_mem;
RESET max_parallel_maintenance_workers;

-- 15% dirty DML on facts (10% UPDATE + 5% DELETE on base rows)
UPDATE facts SET amount = amount + 1.25, score = score + 0.5 WHERE id <= 91200 AND id % 10 = 0;
DELETE FROM facts WHERE id <= 91200 AND id % 20 = 3;

-- 4 unmerged L0 slabs (4 separate partition targets with async_maintenance = off, 4,800 rows -> 96,000 total inserted)
INSERT INTO facts
SELECT 91200 + i, 1, 1 + (i % 48), DATE '2026-01-01' + (i % 25), NULL,
       TIMESTAMPTZ '2026-01-01 00:00:00+00' + (i * INTERVAL '60 seconds'),
       'k' || (i % 8), 'Café', 'C90001', (i % 10)::smallint, 12.50, 5.0, 2,
       '{"latency": 10, "val": "10"}'::jsonb, '[{"kind": "k1", "weight": 2.0}]'::jsonb,
       '{"flag": "ok", "tags": [{"kind": "t1", "score": 3.0}]}'::jsonb, ARRAY['t1', 't2']
FROM generate_series(1, 1200) i;

INSERT INTO facts
SELECT 92400 + i, 150, 1 + (i % 48), DATE '2026-01-01' + (i % 25), NULL,
       TIMESTAMPTZ '2026-01-01 00:00:00+00' + (i * INTERVAL '60 seconds'),
       'k' || (i % 8), 'Über', 'C90002', (i % 10)::smallint, 15.00, 6.0, 3,
       '{"latency": 10.0, "val": "10.0"}'::jsonb, '[{"kind": "k2", "weight": 3.0}]'::jsonb,
       '{"flag": "ok", "tags": [{"kind": "t2", "score": 4.0}]}'::jsonb, ARRAY['t2', 't3']
FROM generate_series(1, 1200) i;

INSERT INTO facts
SELECT 93600 + i, 350, 1 + (i % 48), DATE '2026-01-01' + (i % 25), NULL,
       TIMESTAMPTZ '2026-01-01 00:00:00+00' + (i * INTERVAL '60 seconds'),
       'k' || (i % 8), 'Naïve', 'C90003', (i % 10)::smallint, 17.50, 7.0, 4,
       '{"latency": "10", "val": 10.0}'::jsonb, '[{}]'::jsonb,
       '{"flag": "hold", "tags": [{"kind": "t3", "score": 5.0}]}'::jsonb, ARRAY['t3', 't4']
FROM generate_series(1, 1200) i;

INSERT INTO facts
SELECT 94800 + i, 550, 1 + (i % 48), DATE '2026-01-01' + (i % 25), NULL,
       TIMESTAMPTZ '2026-01-01 00:00:00+00' + (i * INTERVAL '60 seconds'),
       'k' || (i % 8), 'Résumé', 'C90004', (i % 10)::smallint, 20.00, 8.0, 5,
       '{}'::jsonb, '[{"kind": null}]'::jsonb,
       '{"flag": "ok", "tags": [{"kind": "t4", "score": 6.0}]}'::jsonb, ARRAY['t4', 't5']
FROM generate_series(1, 1200) i;

-- 4. Quotes table with heap_free index + sparse 1-dead-row-per-granule state
CREATE TABLE quotes (
    id         bigint PRIMARY KEY,
    entity_id  int NOT NULL,
    dim1_id    int NOT NULL,
    event_date date NOT NULL,
    kind       text NOT NULL,
    px         float8 NOT NULL,
    qty        int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO quotes
SELECT i,
       1 + (i % 600),
       1 + (i % 48),
       DATE '2024-01-01' + (i % 365),
       'k' || (i % 6),
       ((i * 19) % 500) * 0.25,
       1 + (i % 20),
       CASE WHEN i % 40 = 0 THEN TIMESTAMPTZ '2025-05-01 00:00:00+00' ELSE NULL END
FROM generate_series(1, 32768) i;

CREATE INDEX quotes_col ON quotes USING sift_col (
    id, entity_id, dim1_id, event_date, kind, px, qty, deleted_at
) WITH (key_order = 'entity_id, event_date', track_changes = 'ctid', preagg = 'cube(kind: px, qty; deleted_at)');

VACUUM (FREEZE, ANALYZE) quotes;

-- Delete exactly 1 row from each of the 4 entity_id quartiles (sparse 1-dead-row-per-granule on heap_free index)
DELETE FROM quotes WHERE id IN (
    (SELECT min(id) FROM quotes WHERE entity_id = 75),
    (SELECT min(id) FROM quotes WHERE entity_id = 225),
    (SELECT min(id) FROM quotes WHERE entity_id = 375),
    (SELECT min(id) FROM quotes WHERE entity_id = 525)
);

ANALYZE facts, quotes;
