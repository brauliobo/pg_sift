\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
\ir test/common/sql/col/f2/derived_preagg_wal.sql
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.enable_agg = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET maintenance_work_mem = '16MB';

CREATE TABLE ld_entities (
  entity_id int PRIMARY KEY,
  etype text NOT NULL
);
CREATE TABLE ld_lmap (
  id int PRIMARY KEY,
  etype text NOT NULL,
  cat text NOT NULL,
  sub text NOT NULL,
  mapped_cat text,
  mapped_sub text,
  scope_ids int[]
);
CREATE TABLE ld_facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  doc jsonb NOT NULL
);

CREATE INDEX ld_entities_journal ON ld_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX ld_lmap_journal ON ld_lmap USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX ld_lmap_key ON ld_lmap (etype, cat, sub);

-- 24 referenced entities (1..24) plus 1 unreferenced entity (999).
-- 24 daily base parts -> 24 directory records -> multi-leaf COW granule directory (> LEAF_CAP=20).
INSERT INTO ld_entities (entity_id, etype)
SELECT g, 't' || g FROM generate_series(1, 24) g;
INSERT INTO ld_entities VALUES (999, 't_unused');

-- 24 active mapping rows (1 per entity/granule) + 1 unreferenced mapping row (999)
INSERT INTO ld_lmap (id, etype, cat, sub, mapped_cat, mapped_sub, scope_ids)
SELECT g, 't' || g, 'c' || g, 's0', 'mc' || g, 'ms' || g, '{}'::int[]
FROM generate_series(1, 24) g;
INSERT INTO ld_lmap VALUES (999, 't_unused', 'c_unused', 's0', 'mc_u', 'ms_u', '{}');

-- 24 time-sliced immutable base parts (1 per day), 1 granule (128 rows) per part = 3,072 rows total.
-- Part/granule g (0..23) holds exclusively entity_id = g + 1, with 1 hit item and 1 miss item.
INSERT INTO ld_facts (id, entity_id, event_date, doc)
SELECT i,
       1 + (i - 1) / 128,
       DATE '2025-01-01' + ((i - 1) / 128),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c' || (1 + (i - 1) / 128), 'sub', 's0',
                            'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (i % 5) + 1.0),
         jsonb_build_object('cat', 'c_miss_' || (1 + (i - 1) / 128), 'sub', 's0',
                            'pol', 'pos', 'score', 2.0)
       ))
FROM generate_series(1, 3072) i;

VACUUM (FREEZE, ANALYZE) ld_entities, ld_lmap, ld_facts;

CREATE INDEX ld_facts_col ON ld_facts USING sift_col
  (event_date, entity_id, id, doc)
WITH (key_order = 'entity_id, event_date',
      time_slice = '1 day',
      paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      preagg = 'off',
      track_changes = 'ctid');

SELECT 'base_parts', count(*) = 24, sum(granules) = 24
FROM sift.parts('ld_facts_col') WHERE kind = 'immutable';

SELECT $$entity_id -> ld_entities(entity_id, etype) | ld_lmap(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL bypass doc.mapped$$ AS lookup \gset

CREATE INDEX ld_facts_pa ON ld_facts USING sift_preagg (entity_id)
WITH (unnest = 'doc.items', dims = 'mapped_cat, mapped_sub',
      measures = 'avg(score), count(score), per_fact',
      element_enum = 'pol', granularity = 'granule', refresh = 'manual',
      list_lookup = :'lookup');

SELECT $$
WITH items AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id, m.cat, m.sub, m.score
  FROM ld_facts f
  JOIN ld_entities e ON e.entity_id = f.entity_id
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_cat ELSE lm.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_sub ELSE lm.mapped_sub END AS sub,
           it.score
    FROM LATERAL (
      SELECT cat AS src_cat, sub AS src_sub, pol, score
      FROM jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
      WHERE it.score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT mapped_cat, mapped_sub
      FROM ld_lmap
      WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL
        AND ld_lmap.etype = e.etype
        AND ld_lmap.cat = it.src_cat
        AND ld_lmap.sub = it.src_sub
        AND NOT jsonb_exists(f.doc, 'mapped')
      LIMIT 1
    ) lm ON true
  ) m ON true
  WHERE m.cat IS NOT NULL
)
SELECT a.entity_id, a.cat, a.sub, round(avg(a.score)::numeric, 6) AS avg_score, count(DISTINCT a.id) AS total_n
FROM (
  SELECT id, entity_id, cat, sub, avg(score) AS score
  FROM items
  GROUP BY id, entity_id, cat, sub
) a
GROUP BY 1, 2, 3
$$ AS parity_q \gset

CREATE FUNCTION pg_temp.except_all_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
  diff_cnt bigint;
BEGIN
  EXECUTE 'CREATE TEMP TABLE _pa_on ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE _pa_off ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = on;
  SELECT count(*) INTO diff_cnt FROM (
    (SELECT * FROM _pa_on EXCEPT ALL SELECT * FROM _pa_off)
    UNION ALL
    (SELECT * FROM _pa_off EXCEPT ALL SELECT * FROM _pa_on)
  ) d;
  RETURN diff_cnt = 0;
END $$;

CREATE FUNCTION pg_temp.stored_granules(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  pre jsonb;
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  pre := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
  RETURN coalesce((pre->>'Pre-Aggregated Granules')::int, 0);
END $$;

CREATE FUNCTION pg_temp.rel_activity(r regclass) RETURNS bigint LANGUAGE sql AS $$
  SELECT pg_stat_get_xact_blocks_fetched(r)
$$;

SELECT 'initial',
       pg_temp.derived_clean('ld_facts_pa') AS clean,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 24 AS all_stored;

CREATE TEMP TABLE pa_parts_before AS SELECT part_gen FROM sift.parts('ld_facts_pa');

-- 1. Unreferenced mapping UPDATE: 0 granules rescanned, 0 payloads rewritten, 0 lookup scans/fetches, COW root-only dir write
UPDATE ld_lmap SET mapped_sub = 'ms_u2' WHERE id = 999;
SELECT pg_current_wal_insert_lsn() AS wal0 \gset
BEGIN;
SELECT sift.stats_reset() \g /dev/null
SELECT pg_temp.rel_activity('ld_lmap'::regclass) AS lm0,
       pg_temp.rel_activity('ld_entities'::regclass) AS ent0 \gset
SELECT sift.maintain('ld_facts_pa') \g /dev/null
SELECT pg_temp.rel_activity('ld_lmap'::regclass) = :lm0 AS lm_zero,
       pg_temp.rel_activity('ld_entities'::regclass) = :ent0 AS ent_zero \gset
COMMIT;
INSERT INTO preagg_wal_mark DEFAULT VALUES \g /dev/null
SELECT 'unref_lmap_update',
       (SELECT value = 0 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS zero_rescan,
       NOT EXISTS (SELECT part_gen FROM sift.parts('ld_facts_pa') EXCEPT SELECT part_gen FROM pa_parts_before) AS zero_rewrites,
       :'lm_zero'::bool AS zero_lmap_work,
       :'ent_zero'::bool AS zero_ent_work,
       (SELECT count(*) <= 4 FROM pg_temp.preagg_wal_blocks('ld_facts_pa', :'wal0')) AS cow_root_only,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 24 AS all_stored;

-- 2. Unreferenced mapping INSERT: 0 granules rescanned, 0 payloads rewritten, 0 lookup scans/fetches, COW root-only dir write
INSERT INTO ld_lmap VALUES (1000, 't_unused2', 'c_unused2', 's0', 'mc_u2', 'ms_u2', '{}');
SELECT pg_current_wal_insert_lsn() AS wal0 \gset
BEGIN;
SELECT sift.stats_reset() \g /dev/null
SELECT pg_temp.rel_activity('ld_lmap'::regclass) AS lm0,
       pg_temp.rel_activity('ld_entities'::regclass) AS ent0 \gset
SELECT sift.maintain('ld_facts_pa') \g /dev/null
SELECT pg_temp.rel_activity('ld_lmap'::regclass) = :lm0 AS lm_zero,
       pg_temp.rel_activity('ld_entities'::regclass) = :ent0 AS ent_zero \gset
COMMIT;
INSERT INTO preagg_wal_mark DEFAULT VALUES \g /dev/null
SELECT 'unref_lmap_insert',
       (SELECT value = 0 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS zero_rescan,
       NOT EXISTS (SELECT part_gen FROM sift.parts('ld_facts_pa') EXCEPT SELECT part_gen FROM pa_parts_before) AS zero_rewrites,
       :'lm_zero'::bool AS zero_lmap_work,
       :'ent_zero'::bool AS zero_ent_work,
       (SELECT count(*) <= 4 FROM pg_temp.preagg_wal_blocks('ld_facts_pa', :'wal0')) AS cow_root_only,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 24 AS all_stored;

-- 3. Unreferenced entity UPDATE + INSERT: 0 granules rescanned, 0 payloads rewritten, 0 lookup scans/fetches, COW root-only dir write
UPDATE ld_entities SET etype = 't_unused3' WHERE entity_id = 999;
INSERT INTO ld_entities VALUES (1000, 't1');
SELECT pg_current_wal_insert_lsn() AS wal0 \gset
BEGIN;
SELECT sift.stats_reset() \g /dev/null
SELECT pg_temp.rel_activity('ld_lmap'::regclass) AS lm0,
       pg_temp.rel_activity('ld_entities'::regclass) AS ent0 \gset
SELECT sift.maintain('ld_facts_pa') \g /dev/null
SELECT pg_temp.rel_activity('ld_lmap'::regclass) = :lm0 AS lm_zero,
       pg_temp.rel_activity('ld_entities'::regclass) = :ent0 AS ent_zero \gset
COMMIT;
INSERT INTO preagg_wal_mark DEFAULT VALUES \g /dev/null
SELECT 'unref_entity_edits',
       (SELECT value = 0 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS zero_rescan,
       NOT EXISTS (SELECT part_gen FROM sift.parts('ld_facts_pa') EXCEPT SELECT part_gen FROM pa_parts_before) AS zero_rewrites,
       :'lm_zero'::bool AS zero_lmap_work,
       :'ent_zero'::bool AS zero_ent_work,
       (SELECT count(*) <= 4 FROM pg_temp.preagg_wal_blocks('ld_facts_pa', :'wal0')) AS cow_root_only,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 24 AS all_stored;

-- 4. Referenced mapping UPDATE (1 key in granule 0 of part 1): raw-cube remap rescans 0 base rows, 23 parts untouched
TRUNCATE pa_parts_before;
INSERT INTO pa_parts_before SELECT part_gen FROM sift.parts('ld_facts_pa');
UPDATE ld_lmap SET mapped_sub = 'ms1_v2' WHERE id = 1;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('ld_facts_pa') \g /dev/null
SELECT 'ref_lmap_update',
       (SELECT value = 0 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS zero_rescan,
       (SELECT count(*) = 1 FROM (SELECT part_gen FROM sift.parts('ld_facts_pa') EXCEPT SELECT part_gen FROM pa_parts_before) d) AS one_part_rewritten,
       (SELECT count(*) = 23 FROM (SELECT part_gen FROM sift.parts('ld_facts_pa') INTERSECT SELECT part_gen FROM pa_parts_before) k) AS rest_kept,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 24 AS all_stored;

-- 5. Referenced mapping INSERT filling a previously-missing probe key in granule 0: raw-cube remap rescans 0 base rows
TRUNCATE pa_parts_before;
INSERT INTO pa_parts_before SELECT part_gen FROM sift.parts('ld_facts_pa');
INSERT INTO ld_lmap VALUES (1001, 't1', 'c_miss_1', 's0', 'mc_miss_1', 'ms_miss_1', '{}');
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('ld_facts_pa') \g /dev/null
SELECT 'ref_lmap_insert_miss',
       (SELECT value = 0 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS zero_rescan,
       (SELECT count(*) = 1 FROM (SELECT part_gen FROM sift.parts('ld_facts_pa') EXCEPT SELECT part_gen FROM pa_parts_before) d) AS one_part_rewritten,
       (SELECT count(*) = 23 FROM (SELECT part_gen FROM sift.parts('ld_facts_pa') INTERSECT SELECT part_gen FROM pa_parts_before) k) AS rest_kept,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 24 AS all_stored;

-- 6. Referenced mapping predicate change (excluding id=1001): raw-cube remap rescans 0 base rows
TRUNCATE pa_parts_before;
INSERT INTO pa_parts_before SELECT part_gen FROM sift.parts('ld_facts_pa');
UPDATE ld_lmap SET scope_ids = '{42}' WHERE id = 1001;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('ld_facts_pa') \g /dev/null
SELECT 'ref_lmap_pred_change',
       (SELECT value = 0 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS zero_rescan,
       (SELECT count(*) = 1 FROM (SELECT part_gen FROM sift.parts('ld_facts_pa') EXCEPT SELECT part_gen FROM pa_parts_before) d) AS one_part_rewritten,
       (SELECT count(*) = 23 FROM (SELECT part_gen FROM sift.parts('ld_facts_pa') INTERSECT SELECT part_gen FROM pa_parts_before) k) AS rest_kept,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 24 AS all_stored;

-- 7. Referenced mapping DELETE (id=2 in part 2): rescans ONLY 1 granule
TRUNCATE pa_parts_before;
INSERT INTO pa_parts_before SELECT part_gen FROM sift.parts('ld_facts_pa');
DELETE FROM ld_lmap WHERE id = 2;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('ld_facts_pa') \g /dev/null
SELECT 'ref_lmap_delete',
       (SELECT value = 128 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS one_granule,
       (SELECT count(*) = 1 FROM (SELECT part_gen FROM sift.parts('ld_facts_pa') EXCEPT SELECT part_gen FROM pa_parts_before) d) AS one_part_rewritten,
       (SELECT count(*) = 23 FROM (SELECT part_gen FROM sift.parts('ld_facts_pa') INTERSECT SELECT part_gen FROM pa_parts_before) k) AS rest_kept,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 24 AS all_stored;

-- 8. Referenced entity UPDATE (entity_id=1 in part 1): rescans ONLY 1 granule
TRUNCATE pa_parts_before;
INSERT INTO pa_parts_before SELECT part_gen FROM sift.parts('ld_facts_pa');
UPDATE ld_entities SET etype = 't2' WHERE entity_id = 1;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('ld_facts_pa') \g /dev/null
SELECT 'ref_entity_update',
       (SELECT value = 128 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS one_granule,
       (SELECT count(*) = 1 FROM (SELECT part_gen FROM sift.parts('ld_facts_pa') EXCEPT SELECT part_gen FROM pa_parts_before) d) AS one_part_rewritten,
       (SELECT count(*) = 23 FROM (SELECT part_gen FROM sift.parts('ld_facts_pa') INTERSECT SELECT part_gen FROM pa_parts_before) k) AS rest_kept,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 24 AS all_stored;

SELECT 'final_check', pg_temp.derived_clean('ld_facts_pa') AS clean;

SELECT count(*) = 23 AND min(backend_visits) > 0 AS deps_phases_visited
FROM sift._test_phases()
WHERE phase_id = 'col.lookup.deps' AND unit = 'count' AND resource_id IN (
    'add_spec.visits', 'all_xids_covered.visits', 'discover_specs.visits',
    'i64_vec_push.visits', 'i64_vec_unique.visits', 'map_specs.visits',
    'journal_added.visits', 'journal_capture_maps.visits', 'tuple_map_hash.visits',
    'bloom_may_match.visits', 'deps_vec_push.visits', 'range_overlaps_sorted.visits',
    'deps_base_part_pruned.visits', 'gran_deps_finish.visits', 'i64_sets_intersect.visits',
    'map_key_hash.visits', 'sort_unique_i64.visits', 'lookup_plan_part.visits',
    'lookup_attrs_mask.visits', 'dirty_view.visits', 'derived_list_load_deps.visits',
    'derived_list_open_plan.visits', 'validate_part_records.visits'
  );

DROP TABLE ld_facts, ld_lmap, ld_entities, preagg_wal_mark;
DROP EXTENSION pg_sift_test, pg_walinspect, pg_sift;
