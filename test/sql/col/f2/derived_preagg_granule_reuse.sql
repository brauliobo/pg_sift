\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.enable_agg = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET maintenance_work_mem = '16MB';

CREATE TABLE gr_entities (
  entity_id int PRIMARY KEY,
  etype text NOT NULL,
  updated_at timestamptz NOT NULL DEFAULT TIMESTAMPTZ '2025-01-01 00:00:00+00'
);
CREATE TABLE gr_lmap (
  id int PRIMARY KEY,
  etype text NOT NULL,
  cat text NOT NULL,
  sub text NOT NULL,
  mapped_cat text NOT NULL,
  mapped_sub text NOT NULL
);
CREATE TABLE gr_facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  source_id int NOT NULL,
  metrics jsonb NOT NULL,
  doc jsonb NOT NULL
);

CREATE INDEX gr_entities_journal ON gr_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX gr_lmap_journal ON gr_lmap USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX gr_lmap_key ON gr_lmap (etype, cat, sub);

INSERT INTO gr_entities (entity_id, etype)
SELECT g, 't' || (g % 4)
FROM generate_series(1, 32) g;

INSERT INTO gr_lmap (id, etype, cat, sub, mapped_cat, mapped_sub)
SELECT (e * 100) + (c * 10) + s,
       't' || e, 'c' || c, 's' || s,
       'mc' || ((e + c) % 4), 'ms' || ((e + s) % 4)
FROM generate_series(0, 3) e, generate_series(0, 3) c, generate_series(0, 3) s;

-- 2,048 rows -> 16 granules of 128 rows in one immutable base part; enough distinct keys
-- per granule to split both plain and list_lookup preaggs into >= 3 granule-batches under 128kB.
INSERT INTO gr_facts (id, entity_id, event_date, source_id, metrics, doc)
SELECT g,
       1 + ((g - 1) / 128) % 32,
       DATE '2025-01-01' + ((g - 1) % 360),
       g % 8,
       jsonb_build_object(
         'm1', (g % 10) + 1.0,
         'm2', ((g + 3) % 10) + 1.0,
         'm3', ((g + 6) % 10) + 1.0,
         'm4', ((g + 9) % 10) + 1.0
       ),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c' || (g % 4), 'sub', 's' || ((g / 4) % 4),
                            'pol', CASE WHEN g % 2 = 0 THEN 'pos' ELSE 'neg' END, 'score', (g % 5) + 1.0),
         jsonb_build_object('cat', 'c' || ((g + 1) % 4), 'sub', 's' || ((g / 4 + 1) % 4),
                            'pol', 'pos', 'score', (g % 3) + 2.0),
         jsonb_build_object('cat', 'c' || ((g + 2) % 4), 'sub', 's' || ((g / 4 + 2) % 4),
                            'pol', 'neg', 'score', (g % 4) + 1.5)
       ))
FROM generate_series(1, 4096) g;

VACUUM (FREEZE, ANALYZE) gr_entities, gr_lmap, gr_facts;

CREATE INDEX gr_facts_col ON gr_facts USING sift_col
  (id, entity_id, event_date, source_id, metrics, doc)
WITH (key_order = 'entity_id, event_date',
      paths = 'metrics.* float8, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      preagg = 'off',
      track_changes = 'ctid');

SELECT 'base_single_part', count(*) = 1, max(granules) >= 16
FROM sift.parts('gr_facts_col') WHERE kind = 'immutable';

ALTER TABLE gr_facts SET (parallel_workers = 2);
SET max_parallel_maintenance_workers = 2;
CREATE INDEX gr_range_pa ON gr_facts USING sift_preagg (entity_id) INCLUDE (id)
WITH (granularity = 'granule', refresh = 'manual');
SELECT 'parallel ranges', workers_launched = 2 AS parallel, parts_written = 1 AS merged,
       pg_temp.derived_same('SELECT entity_id, count(*), sum(id) FROM gr_facts GROUP BY entity_id') AS exact
FROM sift._test_build_stats();
DROP INDEX gr_range_pa;
SET max_parallel_maintenance_workers = 0;
ALTER TABLE gr_facts RESET (parallel_workers);
SET maintenance_work_mem = '128kB';

-- 1. Plain map-measures granularity = 'granule' preagg
CREATE INDEX gr_plain_pa ON gr_facts USING sift_preagg
  (entity_id, date_trunc('month', event_date::timestamp), source_id)
WITH (unnest = 'metrics.*', measures = 'count(value), avg(value), buckets(value, 4, 8)',
      granularity = 'granule', refresh = 'manual');

-- 2. list_lookup granularity = 'granule' preagg
SELECT $$entity_id -> gr_entities(entity_id, etype) | gr_lmap(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub)$$ AS lookup \gset
CREATE INDEX gr_lookup_pa ON gr_facts USING sift_preagg
  (entity_id, date_trunc('month', event_date::timestamp))
WITH (unnest = 'doc.items', dims = 'mapped_cat, mapped_sub',
      measures = 'avg(score), count(score), per_fact',
      element_enum = 'pol', granularity = 'granule', refresh = 'manual',
      list_lookup = :'lookup');

SELECT 'initial_batches',
       (SELECT count(*) >= 3 FROM sift.parts('gr_plain_pa')) AS plain_multi,
       (SELECT count(*) >= 3 FROM sift.parts('gr_lookup_pa')) AS lookup_multi,
       pg_temp.derived_clean('gr_plain_pa') AS plain_clean,
       pg_temp.derived_clean('gr_lookup_pa') AS lookup_clean;

SELECT $$
SELECT m.key, count(m.value::float8), round(avg(m.value::float8)::numeric, 6)
FROM gr_facts f, jsonb_each_text(f.metrics) m
GROUP BY m.key ORDER BY m.key
$$ AS plain_q \gset
SELECT $$
WITH items AS (
  SELECT f.id, f.entity_id, lm.mapped_cat, lm.mapped_sub, (it->>'score')::float8 AS score
  FROM gr_facts f
  JOIN gr_entities e ON e.entity_id = f.entity_id
  CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
  JOIN gr_lmap lm ON lm.etype = e.etype AND lm.cat = it->>'cat' AND lm.sub = it->>'sub'
)
SELECT mapped_cat, mapped_sub, count(score), round(sum(score)::numeric, 4)
FROM items GROUP BY mapped_cat, mapped_sub ORDER BY mapped_cat, mapped_sub
$$ AS lookup_q \gset

SELECT 'initial_exact',
       pg_temp.derived_same(:'plain_q') AS plain_ok,
       pg_temp.derived_same(:'lookup_q') AS lookup_ok;

-- Snapshot initial part_gens before 1-row delete
CREATE TEMP TABLE plain_before AS SELECT part_gen, bytes FROM sift.parts('gr_plain_pa');
CREATE TEMP TABLE lookup_before AS SELECT part_gen, bytes FROM sift.parts('gr_lookup_pa');

-- Delete 1 row (dirties 1 granule in 1 batch)
DELETE FROM gr_facts WHERE id = 1000;
VACUUM gr_facts;
SELECT sift.maintain('gr_facts_col') \g /dev/null
SELECT sift.maintain('gr_plain_pa') \g /dev/null
SELECT sift.maintain('gr_lookup_pa') \g /dev/null

-- Only 1 batch should get a new part_gen; all other batches must preserve their part_gen!
SELECT 'after_1row_delete_plain',
       (SELECT count(*) = 1 FROM (SELECT part_gen FROM sift.parts('gr_plain_pa') EXCEPT SELECT part_gen FROM plain_before) n) AS only_1_new_batch,
       (SELECT count(*) >= 2 FROM (SELECT part_gen FROM sift.parts('gr_plain_pa') INTERSECT SELECT part_gen FROM plain_before) k) AS preserved_batches,
       pg_temp.derived_clean('gr_plain_pa') AS clean,
       pg_temp.derived_same(:'plain_q') AS exact;

SELECT 'after_1row_delete_lookup',
       (SELECT count(*) = 1 FROM (SELECT part_gen FROM sift.parts('gr_lookup_pa') EXCEPT SELECT part_gen FROM lookup_before) n) AS only_1_new_batch,
       (SELECT count(*) >= 2 FROM (SELECT part_gen FROM sift.parts('gr_lookup_pa') INTERSECT SELECT part_gen FROM lookup_before) k) AS preserved_batches,
       pg_temp.derived_clean('gr_lookup_pa') AS clean,
       pg_temp.derived_same(:'lookup_q') AS exact;

-- Second refresh with no changes must be a complete no-op
TRUNCATE plain_before, lookup_before;
INSERT INTO plain_before SELECT part_gen, bytes FROM sift.parts('gr_plain_pa');
INSERT INTO lookup_before SELECT part_gen, bytes FROM sift.parts('gr_lookup_pa');
SELECT sift.maintain('gr_plain_pa') \g /dev/null
SELECT sift.maintain('gr_lookup_pa') \g /dev/null
SELECT 'noop_refresh',
       NOT EXISTS (SELECT part_gen FROM sift.parts('gr_plain_pa') EXCEPT SELECT part_gen FROM plain_before) AS plain_unchanged,
       NOT EXISTS (SELECT part_gen FROM sift.parts('gr_lookup_pa') EXCEPT SELECT part_gen FROM lookup_before) AS lookup_unchanged;

-- 3. No-op list_lookup journal bump: update non-referenced column updated_at on gr_entities
UPDATE gr_entities SET updated_at = TIMESTAMPTZ '2025-06-01 00:00:00+00' WHERE entity_id = 5;
SELECT sift.maintain('gr_lookup_pa') \g /dev/null
SELECT 'noop_lookup_bump',
       NOT EXISTS (SELECT part_gen FROM sift.parts('gr_lookup_pa') EXCEPT SELECT part_gen FROM lookup_before) AS zero_batches_rewritten,
       pg_temp.derived_clean('gr_lookup_pa') AS clean,
       pg_temp.derived_same(:'lookup_q') AS exact;

-- Following refresh after no-op lookup bump must also be a no-op (stamps updated in ledger)
SELECT sift.maintain('gr_lookup_pa') \g /dev/null
SELECT 'post_noop_lookup_stable',
       NOT EXISTS (SELECT part_gen FROM sift.parts('gr_lookup_pa') EXCEPT SELECT part_gen FROM lookup_before) AS still_unchanged;

-- 4. Referenced list_lookup column change on 1 entity: only affected batch(es) rewritten, unaffected preserved
UPDATE gr_entities SET etype = 't3' WHERE entity_id = 1;
SELECT sift.maintain('gr_lookup_pa') \g /dev/null
SELECT 'real_lookup_change',
       (SELECT count(*) >= 1 FROM (SELECT part_gen FROM sift.parts('gr_lookup_pa') EXCEPT SELECT part_gen FROM lookup_before) n) AS dirty_rebuilt,
       (SELECT count(*) >= 2 FROM (SELECT part_gen FROM sift.parts('gr_lookup_pa') INTERSECT SELECT part_gen FROM lookup_before) k) AS clean_preserved,
       pg_temp.derived_clean('gr_lookup_pa') AS clean,
       pg_temp.derived_same(:'lookup_q') AS exact;

-- 4b. Two stale entities with a clean granule between them: the rebuilt range copies the clean granule's cells
SELECT backend_visits AS cells0 FROM sift._test_phases()
WHERE phase_id = 'col.preagg.section_cells' AND unit = 'count' AND resource_id = 'cells.visits' \gset
UPDATE gr_entities SET etype = 't0' WHERE entity_id IN (13, 15);
SELECT sift.maintain('gr_lookup_pa') \g /dev/null
SELECT 'stale_pair_copies_between', backend_visits > :cells0 AS copied,
       pg_temp.derived_clean('gr_lookup_pa') AS clean,
       pg_temp.derived_same(:'lookup_q') AS exact
FROM sift._test_phases()
WHERE phase_id = 'col.preagg.section_cells' AND unit = 'count' AND resource_id = 'cells.visits';

-- 5. Repeated single-row deletes must not monotonically bloat relation size
SELECT pg_relation_size('gr_plain_pa') AS plain_sz0,
       (SELECT sum(bytes) FROM sift.parts('gr_plain_pa')) AS plain_data0 \gset
DO $$
DECLARE
  i int;
BEGIN
  FOR i IN 1..6 LOOP
    DELETE FROM gr_facts WHERE id = 100 + i * 200;
    PERFORM sift.maintain('gr_facts_col');
    PERFORM sift.maintain('gr_plain_pa');
    PERFORM sift.maintain('gr_lookup_pa');
  END LOOP;
END $$;
VACUUM gr_facts;
SELECT sift.maintain('gr_facts_col') \g /dev/null
SELECT sift.maintain('gr_plain_pa') \g /dev/null
SELECT sift.maintain('gr_lookup_pa') \g /dev/null

SELECT 'repeated_updates_bounded',
       pg_relation_size('gr_plain_pa') <= :plain_sz0 + GREATEST(:plain_data0 * 2, 131072) AS plain_bounded,
       pg_temp.derived_clean('gr_plain_pa') AS plain_clean,
       pg_temp.derived_clean('gr_lookup_pa') AS lookup_clean,
       pg_temp.derived_same(:'plain_q') AS plain_exact,
       pg_temp.derived_same(:'lookup_q') AS lookup_exact;

SELECT 'section_cells_copied', backend_visits > 0 AS visited FROM sift._test_phases()
WHERE phase_id = 'col.preagg.section_cells' AND unit = 'count' AND resource_id = 'cells.visits';

DROP TABLE gr_facts, gr_lmap, gr_entities;
DROP EXTENSION pg_sift_test, pg_sift;
