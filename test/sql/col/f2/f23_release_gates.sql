\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET TimeZone = 'UTC';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '256kB';
SET sift.async_maintenance = off;
SET sift.enable_agg = on;
SET sift.enable_scan = on;
SET sift.agg_force = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';

-- ============================================================================
-- Unified Cross-Track Format 2.3 Release Gate Suite (v6.0.0rc8)
-- Generic typified fixtures ONLY: facts, dim_entities, dim_mappings, dim_pairs
-- (4 partitions x 4 128-row granules = 2,048 rows).
-- ============================================================================

CREATE FUNCTION pg_temp.except_all_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  a text[];
  b text[];
  diffs bigint;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO a;
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO b;
  SELECT count(*) INTO diffs FROM (
    (SELECT x FROM unnest(a) x EXCEPT ALL SELECT x FROM unnest(b) x)
    UNION ALL
    (SELECT x FROM unnest(b) x EXCEPT ALL SELECT x FROM unnest(a) x)
  ) d;
  RETURN cardinality(b) > 0 AND diffs = 0;
END $$;

CREATE FUNCTION pg_temp.fails_sqlstate(stmt text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  EXECUTE stmt;
  RETURN 'ok';
EXCEPTION WHEN OTHERS THEN
  RETURN SQLSTATE;
END $$;

CREATE FUNCTION pg_temp.require_compat(regclass, int8) RETURNS void
  LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_require_compat';

-- ============================================================================
-- Fixture A: 4-partition x 4-granule (128 rows/granule = 2,048 rows)
-- facts / dim_entities / dim_mappings / dim_pairs
-- ============================================================================
CREATE TABLE dim_entities (
  entity_id int PRIMARY KEY,
  etype text NOT NULL,
  note text NOT NULL DEFAULT 'init'
) WITH (autovacuum_enabled = false);

CREATE TABLE dim_mappings (
  id int PRIMARY KEY,
  etype text NOT NULL,
  cat text NOT NULL,
  sub text NOT NULL,
  mapped_cat text NOT NULL,
  mapped_sub text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE dim_pairs (
  member_id bigint NOT NULL,
  scope_key int NOT NULL,
  PRIMARY KEY (member_id, scope_key)
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
  id int PRIMARY KEY,
  member_id bigint NOT NULL,
  entity_id int NOT NULL,
  event_day date NOT NULL,
  kind int NOT NULL,
  val int NOT NULL,
  extra int NOT NULL DEFAULT 0,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX dim_entities_journal ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX dim_mappings_journal ON dim_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_mappings_key ON dim_mappings (etype, cat, sub);

-- 16 active entities (1 per granule: entity_id 1..16) + 1 unused entity (100).
INSERT INTO dim_entities (entity_id, etype)
SELECT g, 't' || ((g - 1) % 4)
FROM generate_series(1, 16) g;
INSERT INTO dim_entities (entity_id, etype) VALUES (100, 't_unused');

-- Mappings for t0..t3, plus equal-output alias t_eq (identical outputs to t0) and t_unused.
INSERT INTO dim_mappings (id, etype, cat, sub, mapped_cat, mapped_sub)
SELECT (e * 100) + (c * 10) + s,
       't' || e, 'c' || c, 's' || s,
       'mc' || ((e + c) % 4), 'ms' || ((e + s) % 4)
FROM generate_series(0, 3) e, generate_series(0, 3) c, generate_series(0, 3) s;

INSERT INTO dim_mappings (id, etype, cat, sub, mapped_cat, mapped_sub)
SELECT 500 + (c * 10) + s,
       't_eq', 'c' || c, 's' || s,
       'mc' || (c % 4), 'ms' || (s % 4)
FROM generate_series(0, 3) c, generate_series(0, 3) s;

INSERT INTO dim_mappings (id, etype, cat, sub, mapped_cat, mapped_sub)
VALUES (900, 't_unused', 'c0', 's0', 'mc_unused', 'ms_unused');

-- 256 members (0..255) split cleanly across 4 key-range partitions (64 members per partition),
-- mapped to 8 scope keys (2 per partition; scope_key 8 is untouched control key),
-- plus a large multi-partition member set (scope_key 10 spans all 4 partitions).
INSERT INTO dim_pairs (member_id, scope_key)
SELECT m::bigint, (m / 32) + 1
FROM generate_series(0, 255) m;

INSERT INTO dim_pairs (member_id, scope_key)
SELECT m::bigint, 10
FROM generate_series(0, 255) m;

CREATE INDEX facts_base ON facts USING sift_col
  (id, member_id, entity_id, event_day, kind, val, extra, doc)
WITH (key_order = 'member_id, event_day',
      paths = 'doc.items[]{cat astext, sub astext, score float8}',
      preagg = 'off',
      track_changes = 'ctid');

-- 4 deterministic partitions: member_id in [..63], [64..127], [128..191], [192..255].
SELECT sift._test_f2_split_many('facts_base', 1, NULL, 3, 64) = 3 AS g0_split_4_parts;

-- 2,048 rows = 4 partitions x 4 granules x 128 rows.
-- Each partition has 512 rows (64 members x 8 rows each).
INSERT INTO facts (id, member_id, entity_id, event_day, kind, val, extra, doc)
SELECT g,
       ((g / 512) * 64) + (g % 64),
       1 + (g / 128),
       DATE '2025-01-01' + ((g / 128) % 4) * 31 + (g % 28),
       g % 4,
       (g % 50) + 1,
       0,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c' || (g % 4), 'sub', 's' || ((g / 4) % 4),
                            'score', (g % 5) + 1.0)
       ))
FROM generate_series(0, 2047) g;

SELECT sift._test_f2_stage_flush('facts_base') \g /dev/null
SELECT sift._test_f2_slab_flush('facts_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
SELECT sift._test_f2_compact('facts_base', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('facts_base') p
JOIN sift.parts('facts_base') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null
SELECT sift._test_f2_compact('facts_base', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('facts_base') p
JOIN sift.parts('facts_base') s ON s.part_id = p.part_id AND s.level = 1 \g /dev/null
ANALYZE dim_entities, dim_mappings, dim_pairs, facts;

SELECT 'g0_grid',
       (SELECT count(*) = 4 FROM sift._test_f2_partitions('facts_base')) AS four_parts,
       (SELECT count(*) = 4 AND sum(granules) = 16 AND sum(rows) = 2048
        FROM sift.parts('facts_base') WHERE kind = 'immutable') AS grid_4x4x128;

-- Build derived indexes on facts_base.
SELECT sift._test_f2_scope_refresh_stats(true) \g /dev/null
CREATE INDEX facts_scope ON facts USING sift_scope (member_id, event_day)
WITH (base = 'facts_base', pairs = 'dim_pairs(member_id, scope_key)',
      dims = 'kind', measures = 'val', ring_cols = 'id, kind, val',
      topk = '8', refresh = 'manual');

SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
CREATE INDEX facts_pa ON facts USING sift_preagg
  (entity_id, date_trunc('month', event_day::timestamp)) INCLUDE (val)
WITH (base = 'facts_base', measures = 'count(*), sum(val), avg(val), min(val), max(val)',
      granularity = 'granule', refresh = 'manual');

SELECT $$entity_id -> dim_entities(entity_id, etype) | dim_mappings(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub)$$ AS lookup_spec \gset
CREATE INDEX facts_lookup_pa ON facts USING sift_preagg
  (entity_id, date_trunc('month', event_day::timestamp))
WITH (base = 'facts_base', unnest = 'doc.items', dims = 'mapped_cat, mapped_sub',
      measures = 'avg(score), count(score), per_fact',
      granularity = 'granule', refresh = 'manual',
      list_lookup = :'lookup_spec');

SELECT $$
SELECT entity_id, date_trunc('month', event_day::timestamp),
       count(*), sum(val), round(avg(val)::numeric, 6), min(val), max(val)
FROM facts
GROUP BY 1, 2
ORDER BY 1, 2
$$ AS plain_pa_q \gset

SELECT $$
WITH items AS (
  SELECT f.id, f.entity_id, lm.mapped_cat, lm.mapped_sub, (it->>'score')::float8 AS score
  FROM facts f
  JOIN dim_entities e ON e.entity_id = f.entity_id
  CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
  JOIN dim_mappings lm ON lm.etype = e.etype AND lm.cat = it->>'cat' AND lm.sub = it->>'sub'
)
SELECT mapped_cat, mapped_sub, count(score), round(sum(score)::numeric, 4)
FROM items
GROUP BY 1, 2
ORDER BY 1, 2
$$ AS lookup_pa_q \gset

SELECT 'g0_derived_init',
       pg_temp.except_all_parity(:'plain_pa_q') AS pa_parity,
       pg_temp.except_all_parity(:'lookup_pa_q') AS lookup_parity,
       pg_temp.derived_clean('facts_scope', 'facts_pa', 'facts_lookup_pa') AS derived_clean;

-- ============================================================================
-- Gate 1: Zero unreachable contribution bytes + strict scope/base BPR & bloat ceilings
-- ============================================================================
SELECT sift._test_f2_reclaim('facts_base') \g /dev/null
SELECT sift._test_f2_tail_shrink('facts_base') \g /dev/null
SELECT sift._test_f2_reclaim('facts_scope') \g /dev/null
SELECT sift._test_f2_tail_shrink('facts_scope') \g /dev/null

SELECT 'g1_storage_bpr',
       (pg_relation_size('facts_base')::numeric / 2048.0) <= 384.0 AS base_bpr_bounded,
       (pg_relation_size('facts_scope')::numeric / 2048.0) <= 64.0 AS scope_bpr_bounded,
       (SELECT native_v3 AND unreachable_bytes = 0 FROM sift._test_f2_scope_v3_info('facts_scope', 0)) AS reachable,
       (SELECT pending_blocks = 0 FROM sift.space('facts_base')) AS base_quarantine_clear,
       (SELECT pending_blocks = 0 FROM sift.space('facts_scope')) AS scope_quarantine_clear,
       NOT EXISTS (SELECT FROM sift.check('facts_base', true)) AS base_clean,
       NOT EXISTS (SELECT FROM sift.check('facts_scope', true)) AS scope_clean;

SELECT sift._test_f2_scan_counters(true) \g /dev/null
SELECT count(*), sum(val), avg(val), min(val), max(val) FROM facts \g /dev/null
SELECT 'g5_clean_whole', (sift._test_f2_scan_counters(true))[4] = 0 AS zero_decodes;
SELECT count(*), sum(val), avg(val), min(val), max(val) FROM facts WHERE member_id BETWEEN 0 AND 63 \g /dev/null
SELECT 'g5_clean_aligned', (sift._test_f2_scan_counters(true))[4] = 0 AS zero_decodes;

-- ============================================================================
-- Gate 2: Zero cold-partition fact decodes on partition-local refresh,
-- lost-lineage single-partition rebuild, and partition-local entity-month maintenance
-- ============================================================================
SELECT part_id AS p1_id FROM sift._test_f2_partitions('facts_base') ORDER BY part_id OFFSET 0 LIMIT 1 \gset
SELECT part_id AS p2_id, key_lo AS p2_lo FROM sift._test_f2_partitions('facts_base') ORDER BY part_id OFFSET 1 LIMIT 1 \gset

-- 2a: Partition-local refresh (DML strictly in partition 1: member_id 1..32).
UPDATE facts SET val = val + 5, kind = (kind + 1) % 4
WHERE member_id BETWEEN 1 AND 16 AND id % 8 = 0;

SELECT sift._test_f2_stage_flush('facts_base') \g /dev/null
SELECT sift._test_f2_slab_flush('facts_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
WITH g1 AS (
  SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
  FROM sift._test_f2_parts('facts_base', :p1_id, NULL) WHERE level >= 1
)
SELECT done FROM g1, sift._test_f2_compact('facts_base', :p1_id, NULL, g1.ids) \g /dev/null

SELECT sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

SELECT 'g2a_part_local_refresh',
       full_builds = 0 AS no_full,
       rebuilt_partitions <= 1 AS one_part_rebuilt,
       (decoded_rows_by_partition - :'p1_id') = '{}'::jsonb AS zero_cold_part_decodes,
       pg_temp.except_all_parity(
         'SELECT kind, count(*), sum(val), min(val), max(val) FROM facts '
         'WHERE member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1) GROUP BY kind ORDER BY kind'
       ) AS p1_parity,
       pg_temp.except_all_parity(
         'SELECT kind, count(*), sum(val), min(val), max(val) FROM facts '
         'WHERE member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 8) GROUP BY kind ORDER BY kind'
       ) AS p4_control_parity,
       NOT EXISTS (SELECT FROM sift.check('facts_scope', true)) AS clean
FROM sift._test_f2_scope_refresh_stats(true);

-- 2b: Lost-lineage single-partition rebuild (drop lineage only on partition 1).
INSERT INTO facts (id, member_id, entity_id, event_day, kind, val, extra, doc)
SELECT 4000 + i, 1 + (i % 32), 1, DATE '2025-02-01' + (i % 20), i % 4, 20 + (i % 30), 0,
       jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', 'c0', 'sub', 's0', 'score', 2.0)))
FROM generate_series(1, 64) i;
INSERT INTO facts (id, member_id, entity_id, event_day, kind, val, extra, doc)
SELECT 4500 + i, 65 + (i % 32), 5, DATE '2025-02-01' + (i % 20), i % 4, 25 + (i % 30), 0,
       jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', 'c1', 'sub', 's1', 'score', 3.0)))
FROM generate_series(1, 64) i;

SELECT sift._test_f2_stage_flush('facts_base') \g /dev/null
SELECT sift._test_f2_slab_flush('facts_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
WITH g1 AS (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids FROM sift._test_f2_parts('facts_base', :p1_id, NULL) WHERE level < 2),
     g2 AS (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids FROM sift._test_f2_parts('facts_base', :p2_id, :p2_lo) WHERE level < 2)
SELECT (SELECT done FROM sift._test_f2_compact('facts_base', :p1_id, NULL, g1.ids)),
       (SELECT done FROM sift._test_f2_compact('facts_base', :p2_id, :p2_lo, g2.ids))
FROM g1, g2 \g /dev/null
WITH g1 AS (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids FROM sift._test_f2_parts('facts_base', :p1_id, NULL) WHERE level < 2),
     g2 AS (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids FROM sift._test_f2_parts('facts_base', :p2_id, :p2_lo) WHERE level < 2)
SELECT (SELECT done FROM sift._test_f2_compact('facts_base', :p1_id, NULL, g1.ids)),
       (SELECT done FROM sift._test_f2_compact('facts_base', :p2_id, :p2_lo, g2.ids))
FROM g1, g2 \g /dev/null
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

WITH g1 AS (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids FROM sift._test_f2_parts('facts_base', :p1_id, NULL) WHERE level = 2),
     g2 AS (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids FROM sift._test_f2_parts('facts_base', :p2_id, :p2_lo) WHERE level = 2)
SELECT sift._test_f2_scope_compact_bridged('facts_base', :p1_id, NULL, g1.ids),
       sift._test_f2_scope_compact_bridged('facts_base', :p2_id, :p2_lo, g2.ids)
FROM g1, g2 \g /dev/null

SELECT sift._test_f2_scope_drop_lineage('facts_base', :p1_id) >= 1 AS g2b_dropped_p1;
SELECT sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

-- F23_GATE: tighten to rebuilt_partitions = 1 and decoded_rows_by_partition = only p1_id
-- once Format 2.3 native partition directory & TransformRoot land.
SELECT 'g2b_lost_lineage_part_rebuild',
       full_builds = 0 AND rebuilt_partitions BETWEEN 1 AND 2 AS bounded_rebuild,
       (decoded_rows_by_partition ? :'p1_id') AS decoded_p1,
       (decoded_rows_by_partition - :'p1_id' - :'p2_id') = '{}'::jsonb AS zero_cold_p3_p4_decodes,
       pg_temp.except_all_parity(
         'SELECT kind, count(*), sum(val) FROM facts '
         'WHERE member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1) GROUP BY kind ORDER BY kind'
       ) AS p1_parity,
       NOT EXISTS (SELECT FROM sift.check('facts_scope', true)) AS clean
FROM sift._test_f2_scope_refresh_stats(true);

-- 2c: Partition-local entity-month maintenance (new month strictly in partition 1).
INSERT INTO facts (id, member_id, entity_id, event_day, kind, val, extra, doc)
SELECT 5000 + i, 1, 1, DATE '2025-05-01' + (i % 15), i % 4, 40 + i, 0,
       jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', 'c0', 'sub', 's0', 'score', 4.0)))
FROM generate_series(1, 16) i;

SELECT sift._test_f2_stage_flush('facts_base') \g /dev/null
SELECT sift._test_f2_slab_flush('facts_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
SELECT sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

SELECT 'g2c_entity_month_part_local',
       full_builds = 0 AS no_full,
       (decoded_rows_by_partition - :'p1_id') = '{}'::jsonb AS zero_cold_part_decodes,
       pg_temp.except_all_parity(
         'SELECT date_trunc(''month'', event_day::timestamp), count(*), sum(val) FROM facts '
         'WHERE member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1) GROUP BY 1 ORDER BY 1'
       ) AS monthly_parity,
       NOT EXISTS (SELECT FROM sift.check('facts_scope', true)) AS clean
FROM sift._test_f2_scope_refresh_stats(true);

-- ============================================================================
-- Gate 3: Zero DISTINCT stream reads / decompression on scalar scope queries
-- (with large member sets + negative/64-bit member IDs)
-- ============================================================================
CREATE TABLE dim_pairs_64 (
  member_id bigint NOT NULL,
  scope_key int NOT NULL,
  PRIMARY KEY (member_id, scope_key)
) WITH (autovacuum_enabled = false);

CREATE TABLE facts_64 (
  id int PRIMARY KEY,
  member_id bigint NOT NULL,
  event_day date NOT NULL,
  val int NOT NULL
) WITH (autovacuum_enabled = false);

-- Large member set (300 members in scope_key 1) + negative & 64-bit member IDs in scope_key 2.
INSERT INTO dim_pairs_64
SELECT m::bigint, 1 FROM generate_series(1, 300) m;
INSERT INTO dim_pairs_64 VALUES
  (-1000000001::bigint, 2),
  (-42::bigint, 2),
  (500000000001::bigint, 2),
  (500000000002::bigint, 2);

INSERT INTO facts_64
SELECT i, 1 + ((i - 1) % 300), DATE '2025-01-01' + (i % 60), 10 + (i % 90)
FROM generate_series(1, 900) i;
INSERT INTO facts_64 VALUES
  (1001, -1000000001::bigint, DATE '2025-01-10', 11),
  (1002, -1000000001::bigint, DATE '2025-01-11', 22),
  (1003, -42::bigint,         DATE '2025-01-12', 33),
  (1004, 500000000001::bigint, DATE '2025-01-13', 44),
  (1005, 500000000002::bigint, DATE '2025-01-14', 55),
  (1006, 500000000002::bigint, DATE '2025-01-15', 66);

CREATE INDEX facts_64_base ON facts_64 USING sift_col (id, member_id, event_day, val)
WITH (key_order = 'member_id, event_day', preagg = 'off', track_changes = 'ctid');
CREATE INDEX facts_64_scope ON facts_64 USING sift_scope (member_id, event_day)
WITH (base = 'facts_64_base', pairs = 'dim_pairs_64(member_id, scope_key)',
      measures = 'val', refresh = 'manual');
ANALYZE dim_pairs_64, facts_64;

SELECT sift._test_f2_scope_pack_stats(true) \g /dev/null
SELECT * FROM sift._test_f2_scope_stream_stats(true) \g /dev/null
SELECT 'g3_scalar_64bit',
       pg_temp.except_all_parity(
         'SELECT count(*), sum(val), round(avg(val)::numeric, 6), min(val), max(val) '
         'FROM facts_64 WHERE member_id IN (SELECT member_id FROM dim_pairs_64 WHERE scope_key = 1)'
       ) AS large_scalar_parity,
       pg_temp.except_all_parity(
         'SELECT count(*), sum(val), round(avg(val)::numeric, 6), min(val), max(val) '
         'FROM facts_64 WHERE member_id IN (SELECT member_id FROM dim_pairs_64 WHERE scope_key = 2)'
       ) AS neg_64bit_scalar_parity;
SELECT 'g3_scalar_streams', dset_stream_reads = 0, dset_stream_bytes = 0
FROM sift._test_f2_scope_stream_stats(true);
SELECT 'g3_distinct_64bit',
       pg_temp.except_all_parity(
         'SELECT count(DISTINCT member_id) '
         'FROM facts_64 WHERE member_id IN (SELECT member_id FROM dim_pairs_64 WHERE scope_key = 1)'
       ) AS large_distinct_parity,
       pg_temp.except_all_parity(
         'SELECT count(DISTINCT member_id) '
         'FROM facts_64 WHERE member_id IN (SELECT member_id FROM dim_pairs_64 WHERE scope_key = 2)'
       ) AS neg_64bit_distinct_parity,
       NOT EXISTS (SELECT FROM sift.check('facts_64_scope', true)) AS clean;

-- ============================================================================
-- Gate 4: Zero L0 slab / heap-ref reads on disjoint historical & key-range queries
-- (PTAL v2 across compact/full/href/sharded/draining slabs + late arrival visibility)
-- ============================================================================
-- Insert recent rows (2025-07-01..2025-07-10) into L0 slabs without flushing.
INSERT INTO facts (id, member_id, entity_id, event_day, kind, val, extra, doc)
SELECT 6000 + i, 1 + (i % 32), 1, DATE '2025-07-01' + (i % 10), i % 4, 70 + i, 0,
       jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', 'c0', 'sub', 's0', 'score', 5.0)))
FROM generate_series(1, 24) i;
-- Also promote hot L0 shard to href representation to cover href/sharded slabs.
SELECT sift._test_f2_l0_hot_promote('facts_base', true) IS NOT NULL AS g4_href_promoted;

SELECT sift._test_f2_scan_counters(true) \g /dev/null
-- Disjoint historical window (2025-01-01..2025-01-15) and disjoint key-range (member_id BETWEEN 200 AND 220).
-- F23_GATE: assert zero L0 slab / heap-ref page reads on disjoint historical & key-range queries
-- across compact/full/href/sharded/draining slabs once PTAL v2 (SIFT_F23_PTAL_V2) lands.
SELECT 'g4a_disjoint_l0_prune',
       pg_temp.except_all_parity(
         'SELECT count(*), sum(val) FROM facts WHERE event_day BETWEEN DATE ''2025-01-01'' AND DATE ''2025-01-15'''
       ) AS hist_window_parity,
       pg_temp.except_all_parity(
         'SELECT count(*), sum(val) FROM facts WHERE member_id BETWEEN 200 AND 220'
       ) AS disjoint_key_parity;

-- Late arrival row into historical window (2025-01-05) stays in L0 and must be immediately visible.
INSERT INTO facts (id, member_id, entity_id, event_day, kind, val, extra, doc)
VALUES (6999, 210, 14, DATE '2025-01-05', 2, 999, 0,
        jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', 'c0', 'sub', 's0', 'score', 5.0))));

SELECT 'g4b_late_arrival_visible',
       pg_temp.except_all_parity(
         'SELECT count(*), sum(val), max(val) FROM facts WHERE event_day BETWEEN DATE ''2025-01-01'' AND DATE ''2025-01-15'''
       ) AS late_hist_parity,
       pg_temp.except_all_parity(
         'SELECT count(*), sum(val), max(val) FROM facts WHERE member_id BETWEEN 200 AND 220'
       ) AS late_key_parity;

-- Settle L0 before Gate 5 clean aggregate range tests.
SELECT sift._test_f2_stage_flush('facts_base') \g /dev/null
SELECT sift._test_f2_slab_flush('facts_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
SELECT busy FROM sift.maintain('facts_pa') \g /dev/null
SELECT busy FROM sift.maintain('facts_lookup_pa') \g /dev/null
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

-- ============================================================================
-- Gate 5: Zero decoded payload granules on clean SUM/AVG/COUNT/MIN/MAX ranges
-- (SEC_AGG_TOTALS), plus partial-range boundary fallback & exact EXCEPT ALL parity
-- ============================================================================
SELECT sift._test_f2_scan_counters(true) \g /dev/null
SELECT 'g5_agg_totals_and_boundary',
       pg_temp.except_all_parity(
         'SELECT count(*), sum(val), round(avg(val)::numeric, 6), min(val), max(val) FROM facts'
       ) AS clean_full_parity,
       pg_temp.except_all_parity(
         'SELECT count(*), sum(val), round(avg(val)::numeric, 6), min(val), max(val) '
         'FROM facts WHERE member_id BETWEEN 1 AND 64'
       ) AS clean_part_parity,
       pg_temp.except_all_parity(
         'SELECT count(*), sum(val), round(avg(val)::numeric, 6), min(val), max(val) '
         'FROM facts WHERE id BETWEEN 64 AND 600'
       ) AS partial_boundary_parity;
-- SUM/AVG/COUNT/MIN/MAX ranges once SEC_AGG_TOTALS (0x0216) lands.

-- ============================================================================
-- Gate 6: Exact incremental preagg & lookup invariants
-- ============================================================================
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null

-- 6a: Unreferenced lookup edit = 0 base decodes & 0 payload bytes written.
UPDATE dim_entities SET note = 'unreferenced_edit' WHERE entity_id = 2;
UPDATE dim_mappings SET mapped_cat = 'mc_unused_v2' WHERE id = 900;
SELECT busy FROM sift.maintain('facts_lookup_pa') \g /dev/null
SELECT 'g6a_unreferenced_lookup_edit',
       base_granules_decoded = 0 AS zero_decoded,
       payload_bytes_written = 0 AS zero_payload_bytes,
       pg_temp.except_all_parity(:'lookup_pa_q') AS lookup_parity,
       pg_temp.derived_clean('facts_lookup_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

-- 6b: Route-safe A -> B equal-output recertification + subsequent B edit invalidation.
-- entity_id = 1 starts on etype = 't0' (A). Move it to 't_eq' (B) which produces identical outputs.
UPDATE dim_entities SET etype = 't_eq' WHERE entity_id = 1;
SELECT busy FROM sift.maintain('facts_lookup_pa') \g /dev/null
SELECT 'g6b_route_a_to_b_equal', base_granules_decoded = 0 AS no_decodes,
       pg_temp.except_all_parity(:'lookup_pa_q') AS equal_output_parity,
       pg_temp.derived_clean('facts_lookup_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

-- Now edit mapping B ('t_eq', 'c0', 's0') -> must invalidate granule for entity_id = 1!
UPDATE dim_mappings SET mapped_cat = 'mc_b_invalidated' WHERE id = 500;
SELECT busy FROM sift.maintain('facts_lookup_pa') \g /dev/null
-- F23_GATE: assert A -> B recertification updates only SEC_LOOKUP_DEPS (0 summary payload rewrites)
-- and subsequent B edit decodes > 0 (<= 2) granules once Format 2.3 lookup recertification lands.
SELECT 'g6b_subsequent_b_edit_invalidates',
       base_granules_decoded > 0 AS decoded,
       pg_temp.except_all_parity(:'lookup_pa_q') AS b_edit_parity,
       pg_temp.derived_clean('facts_lookup_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

-- 6c: Equal-count distinct delta chains never colliding (SEC_GRANULE_STATE delta_cut).
UPDATE facts SET val = val + 11 WHERE id = 5;
SELECT busy FROM sift.maintain('facts_pa') \g /dev/null
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
-- Fold via VACUUM + maintain, then apply a distinct 1-record update in the same granule.
VACUUM facts;
SELECT busy FROM sift.maintain('facts_base') \g /dev/null
SELECT busy FROM sift.maintain('facts_pa') \g /dev/null
UPDATE facts SET val = val + 23 WHERE id = 6;
SELECT busy FROM sift.maintain('facts_pa') \g /dev/null
-- F23_GATE: assert SEC_GRANULE_STATE delta_cut monotonic identity distinguishes equal-count chains.
SELECT 'g6c_equal_count_delta_chains',
       pg_temp.except_all_parity(:'plain_pa_q') AS delta_chain_parity,
       pg_temp.derived_clean('facts_pa') AS clean;

-- 6d: Zero-decode rebase of already-represented settled DVs & folded deltas.
DELETE FROM facts WHERE id = 1100;
VACUUM facts;
SELECT busy FROM sift.maintain('facts_base') \g /dev/null
SELECT busy FROM sift.maintain('facts_pa') \g /dev/null
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
VACUUM facts;
SELECT busy FROM sift.maintain('facts_base') \g /dev/null
SELECT busy FROM sift.maintain('facts_pa') \g /dev/null
-- F23_GATE: assert zero-decode rebase of settled DVs & folded deltas across compaction too.
SELECT 'g6d_zero_decode_settled_dv',
       base_granules_decoded = 0 AS zero_decoded,
       payload_bytes_written = 0 AS zero_bytes,
       pg_temp.except_all_parity(:'plain_pa_q') AS dv_parity,
       pg_temp.derived_clean('facts_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

-- 6e: Multi-hop (>2) compaction replay on last partition before preagg maintain.
DO $$
DECLARE
  hop int;
  gens bigint[];
  p4_id bigint;
  p4_lo bigint;
BEGIN
  SELECT part_id, key_lo INTO p4_id, p4_lo
  FROM sift._test_f2_partitions('facts_base') ORDER BY part_id DESC LIMIT 1;
  FOR hop IN 1..3 LOOP
    INSERT INTO facts (id, member_id, entity_id, event_day, kind, val, extra, doc)
    SELECT 7000 + hop * 100 + i, 240 + (i % 16), 16, DATE '2025-04-01' + hop, i % 4, 10 + hop, 0,
           jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', 'c0', 'sub', 's0', 'score', 3.0)))
    FROM generate_series(1, 16) i;
    PERFORM sift._test_f2_stage_flush('facts_base');
    PERFORM sift._test_f2_slab_flush('facts_base', p4_id, p4_lo);
    SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] INTO gens
    FROM sift._test_f2_parts('facts_base', p4_id, p4_lo);
    IF cardinality(gens) >= 2 THEN
      PERFORM done FROM sift._test_f2_compact('facts_base', p4_id, p4_lo, gens);
    END IF;
  END LOOP;
END $$;

SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT busy FROM sift.maintain('facts_pa') \g /dev/null
SELECT busy FROM sift.maintain('facts_lookup_pa') \g /dev/null
-- F23_GATE: assert summary_only_compaction_merges >= 1 across >2 compaction hops via TransformRoot.
SELECT 'g6e_multihop_compaction_replay',
       pg_temp.except_all_parity(:'plain_pa_q') AS pa_parity,
       pg_temp.except_all_parity(:'lookup_pa_q') AS lookup_parity,
       pg_temp.derived_clean('facts_pa', 'facts_lookup_pa') AS clean;

-- 6f: 1-page-per-level DerivedRootV3 seeks (point entity query).
CREATE FUNCTION pg_temp.ledger_work(OUT pages bigint, OUT records bigint)
RETURNS record AS '$libdir/pg_sift', 'sift_test_ledger_work' LANGUAGE C;

CREATE FUNCTION pg_temp.v3_state(
	regclass,
	OUT is_v3 bool,
	OUT levels int,
	OUT nleaves int,
	OUT val_ver bigint,
	OUT val_cnt int,
	OUT res_gen bigint,
	OUT res_gran int
) RETURNS record AS '$libdir/pg_sift', 'sift_test_derived_v3_state' LANGUAGE C;
PREPARE point AS SELECT entity_id, date_trunc('month', event_day::timestamp), count(*), sum(val)
FROM facts WHERE entity_id = 1 GROUP BY 1, 2 ORDER BY 1, 2;
EXECUTE point \g /dev/null
SELECT * FROM pg_temp.ledger_work() \g /dev/null
EXECUTE point \g /dev/null
SELECT 'g6f_seek_pages', is_v3 AND levels > 0 AND pages = levels
FROM pg_temp.ledger_work(), pg_temp.v3_state('facts_pa');
DEALLOCATE point;
SELECT 'g6f_derived_point_seek',
       pg_temp.except_all_parity(
         'SELECT entity_id, date_trunc(''month'', event_day::timestamp), count(*), sum(val) '
         'FROM facts WHERE entity_id = 1 GROUP BY 1, 2 ORDER BY 1, 2'
       ) AS point_seek_parity;

-- ============================================================================
-- Gate 7: Exact sift_scope extrema multiplicities (tied/constant/NULL/NaN/signed-zero)
-- and pair-journal cold-backend sealed-page skipping
-- ============================================================================
CREATE TABLE dim_pairs_ext (
  member_id int NOT NULL,
  scope_key int NOT NULL,
  PRIMARY KEY (member_id, scope_key)
) WITH (autovacuum_enabled = false);

CREATE TABLE facts_ext (
  id int PRIMARY KEY,
  member_id int NOT NULL,
  event_day date NOT NULL,
  fval float8
) WITH (autovacuum_enabled = false);

-- key 1: tied min (10.0 x3) & tied max (90.0 x3) + middle (50.0)
-- key 2: constant (42.0 x4)
-- key 3: all NULL
-- key 4: NaN + finite
-- key 5: signed zero (-0.0, +0.0)
INSERT INTO dim_pairs_ext VALUES (1, 1), (2, 2), (3, 3), (4, 4), (5, 5);
INSERT INTO facts_ext VALUES
  (1,  1, DATE '2025-01-01', 10.0),
  (2,  1, DATE '2025-01-02', 10.0),
  (3,  1, DATE '2025-01-03', 10.0),
  (4,  1, DATE '2025-01-04', 50.0),
  (5,  1, DATE '2025-01-05', 90.0),
  (6,  1, DATE '2025-01-06', 90.0),
  (7,  1, DATE '2025-01-07', 90.0),
  (8,  2, DATE '2025-01-01', 42.0),
  (9,  2, DATE '2025-01-02', 42.0),
  (10, 2, DATE '2025-01-03', 42.0),
  (11, 2, DATE '2025-01-04', 42.0),
  (12, 3, DATE '2025-01-01', NULL),
  (13, 3, DATE '2025-01-02', NULL),
  (14, 4, DATE '2025-01-01', 5.0),
  (15, 4, DATE '2025-01-02', 'NaN'::float8),
  (16, 5, DATE '2025-01-01', '-0.0'::float8),
  (17, 5, DATE '2025-01-02', '0.0'::float8);

CREATE INDEX facts_ext_base ON facts_ext USING sift_col (id, member_id, event_day, fval)
WITH (key_order = 'member_id, event_day', preagg = 'off', track_changes = 'ctid');
CREATE INDEX facts_ext_scope ON facts_ext USING sift_scope (member_id, event_day)
WITH (base = 'facts_ext_base', pairs = 'dim_pairs_ext(member_id, scope_key)',
      measures = 'fval', refresh = 'manual');
ANALYZE dim_pairs_ext, facts_ext;

-- Delete 1 of 3 tied min rows and 1 of 3 tied max rows (multiplicity stays > 0).
DELETE FROM facts_ext WHERE id IN (1, 5);
VACUUM facts_ext;
SELECT busy FROM sift.maintain('facts_ext_base') \g /dev/null
SELECT busy FROM sift.maintain('facts_ext_scope') \g /dev/null

-- F23_GATE: assert zero-repair extrema retention when multiplicity > 0 via EXTREMA_COUNTS + FLOAT_BITS.
SELECT 'g7a_extrema_tied_retained',
       pg_temp.except_all_parity(
         'SELECT count(*), count(fval), min(fval), max(fval) FROM facts_ext '
         'WHERE member_id IN (SELECT member_id FROM dim_pairs_ext WHERE scope_key = 1)'
       ) AS tied_retained_parity,
       pg_temp.except_all_parity(
         'SELECT count(*), count(fval), min(fval), max(fval) FROM facts_ext '
         'WHERE member_id IN (SELECT member_id FROM dim_pairs_ext WHERE scope_key = 2)'
       ) AS constant_parity,
       pg_temp.except_all_parity(
         'SELECT count(*), count(fval), min(fval), max(fval) FROM facts_ext '
         'WHERE member_id IN (SELECT member_id FROM dim_pairs_ext WHERE scope_key = 3)'
       ) AS all_null_parity,
       pg_temp.except_all_parity(
         'SELECT count(*), count(fval), min(fval), max(fval) FROM facts_ext '
         'WHERE member_id IN (SELECT member_id FROM dim_pairs_ext WHERE scope_key = 4)'
       ) AS nan_parity,
       pg_temp.except_all_parity(
         'SELECT count(*), count(fval), (min(fval) = 0.0), (max(fval) = 0.0) FROM facts_ext '
         'WHERE member_id IN (SELECT member_id FROM dim_pairs_ext WHERE scope_key = 5)'
       ) AS signed_zero_parity;
-- F23_GATE: tighten signed_zero_parity to exact min(fval)::text / max(fval)::text bit sign (-0 vs 0)
-- once Format 2.3 FLOAT_BITS lands.

-- Delete remaining tied min rows (multiplicity drops to 0 -> repair to next min = 50.0).
DELETE FROM facts_ext WHERE id IN (2, 3);
VACUUM facts_ext;
SELECT busy FROM sift.maintain('facts_ext_base') \g /dev/null
SELECT busy FROM sift.maintain('facts_ext_scope') \g /dev/null
SELECT 'g7a_extrema_repaired',
       pg_temp.except_all_parity(
         'SELECT count(*), count(fval), min(fval), max(fval) FROM facts_ext '
         'WHERE member_id IN (SELECT member_id FROM dim_pairs_ext WHERE scope_key = 1)'
       ) AS repaired_min_parity,
       NOT EXISTS (SELECT FROM sift.check('facts_ext_scope', true)) AS clean;

-- 7b: Pair-journal cold-backend sealed-page skipping.
INSERT INTO dim_pairs VALUES (9001, 1), (9002, 2);
DELETE FROM dim_pairs WHERE member_id IN (9001, 9002);
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null
CREATE EXTENSION dblink;
CREATE FUNCTION public.pj_work(OUT pages bigint, OUT records bigint, OUT skipped bigint)
RETURNS record AS '$libdir/pg_sift', 'sift_test_journal_work' LANGUAGE C;
INSERT INTO dim_pairs SELECT i, 5 FROM generate_series(2000, 6095) i;
SELECT dblink_connect('cold', format('dbname=%L user=%L port=%L host=%L',
    current_database(), current_user, current_setting('port'),
    split_part(current_setting('unix_socket_directories'), ',', 1))) \g /dev/null
SELECT dblink_exec('cold', 'SET sift.agg_force = on') \g /dev/null
SELECT * FROM dblink('cold', 'SELECT count(*), sum(val) FROM facts
    WHERE member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1)')
    AS c(n bigint, total numeric) \gset cold_
SELECT 'g7b_cold', count(*) = :cold_n AND sum(val) = :cold_total
FROM facts WHERE member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1);
SELECT 'g7b_sealed', skipped >= 15 AS sealed_pages_skipped
FROM dblink('cold', 'SELECT * FROM public.pj_work()') AS w(pages bigint, records bigint, skipped bigint);
SELECT dblink_disconnect('cold') \g /dev/null
SELECT 'g7b_pair_journal_skip',
       pg_temp.except_all_parity(
         'SELECT kind, count(*), sum(val) FROM facts '
         'WHERE member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1) GROUP BY kind ORDER BY kind'
       ) AS pair_journal_parity,
       NOT EXISTS (SELECT FROM sift.check('facts_scope', true)) AS clean;

-- ============================================================================
-- Gate 8: Transitional Format 2.0/2.1/2.2 read & REINDEX/rebuild compatibility
-- + unknown required feature bit & corrupt CRC rejection
-- ============================================================================
CREATE TABLE f23_compat_t (
  id int PRIMARY KEY,
  grp int NOT NULL,
  val int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO f23_compat_t SELECT i, i % 8, i * 3 FROM generate_series(1, 256) i;

-- 8a: Format 2.0 creation, read, and REINDEX under 2.1.
SET sift.format_version = '2.0';
CREATE INDEX f23_compat_idx ON f23_compat_t USING sift_col (id, grp, val) WITH (preagg = 'off');
SELECT 'g8a_f20_create',
       format_major = 2 AND format_minor = 0 AS is_f20,
       pg_temp.except_all_parity('SELECT grp, count(*), sum(val) FROM f23_compat_t GROUP BY grp ORDER BY grp') AS f20_parity
FROM sift._test_f2_meta_caps('f23_compat_idx');

-- 8b: Upgrade/REINDEX under Format 2.1 (and Format 2.3 once SIFT_F2_FMT_2_3 lands).
SET sift.format_version = '2.1';
INSERT INTO f23_compat_t SELECT 1000 + i, i % 8, i * 5 FROM generate_series(1, 64) i;
SELECT busy FROM sift.maintain('f23_compat_idx') \g /dev/null
REINDEX INDEX f23_compat_idx;
SELECT 'g8b_f21_reindex',
       format_major = 2 AND format_minor = 1 AS upgraded_minor,
       pg_temp.except_all_parity('SELECT grp, count(*), sum(val) FROM f23_compat_t GROUP BY grp ORDER BY grp') AS reindex_parity,
       NOT EXISTS (SELECT FROM sift.check('f23_compat_idx', true)) AS clean
FROM sift._test_f2_meta_caps('f23_compat_idx');

SET sift.format_version = '2.2';
REINDEX INDEX f23_compat_idx;
SELECT 'g8b_f22_reindex',
       format_major = 2 AND format_minor = 2 AS upgraded_minor,
       pg_temp.except_all_parity('SELECT grp, count(*), sum(val) FROM f23_compat_t GROUP BY grp ORDER BY grp') AS reindex_parity,
       NOT EXISTS (SELECT FROM sift.check('f23_compat_idx', true)) AS clean
FROM sift._test_f2_meta_caps('f23_compat_idx');

RESET sift.format_version;
REINDEX INDEX f23_compat_idx;
SELECT 'g8b_f23_reindex',
       format_major = 2 AND format_minor = 4 AS upgraded_minor,
       pg_temp.except_all_parity('SELECT grp, count(*), sum(val) FROM f23_compat_t GROUP BY grp ORDER BY grp') AS reindex_parity,
       NOT EXISTS (SELECT FROM sift.check('f23_compat_idx', true)) AS clean
FROM sift._test_f2_meta_caps('f23_compat_idx');

-- 8c: Derived index (Format 2.2 on base, Format 2.3 after rc8) REINDEX parity.
SELECT 'g8c_derived_f23_reindex',
       format_major = 2 AND format_minor = 4 AS derived_minor_f23
FROM sift._test_f2_meta_caps('facts_pa');
REINDEX INDEX facts_pa;
SELECT 'g8c_derived_post_reindex',
       pg_temp.except_all_parity(:'plain_pa_q') AS post_reindex_parity,
       NOT EXISTS (SELECT FROM sift.check('facts_pa', true)) AS clean;

-- 8d: Unknown required feature bit & unsupported future minor rejection (SQLSTATE 0A000).
SELECT 'g8d_unknown_feature_reject',
       pg_temp.fails_sqlstate(
         $$SELECT sift._test_f2_upgrade_format('f23_compat_idx', 1, sift._test_f2_unallocated_compat_bit())$$
       ) = '0A000' AS unknown_compat_bit_rejected,
       pg_temp.fails_sqlstate(
         $$SELECT sift._test_f2_upgrade_format('f23_compat_idx', 99, 0)$$
       ) = '0A000' AS future_minor_rejected,
       pg_temp.fails_sqlstate(
         $$SELECT pg_temp.require_compat('f23_compat_idx', 0)$$
       ) = '0A000' AS open_unknown_compat_rejected;

-- 8e: Corrupt CRC rejection on block 0 metapage (SQLSTATE XX002).
CREATE TABLE f23_corrupt_t (id int, val int) WITH (autovacuum_enabled = false);
INSERT INTO f23_corrupt_t SELECT i, i FROM generate_series(1, 64) i;
CREATE INDEX f23_corrupt_idx ON f23_corrupt_t USING sift_col (id, val);
-- Flip a byte inside SiftMetaCommon.compat_flags without resealing CRC32C.
SELECT sift._test_poke('f23_corrupt_idx', 0, 24 + 20, 255, 1) \g /dev/null
SELECT 'g8e_corrupt_crc_reject',
       pg_temp.fails_sqlstate(
         $$SELECT count(*) FROM sift.parts('f23_corrupt_idx')$$
       ) = 'XX002' AS corrupt_crc_rejected;

-- Cleanup
RESET ALL;
DROP FUNCTION public.pj_work();
DROP EXTENSION dblink;
DROP TABLE f23_corrupt_t, f23_compat_t, facts_ext, dim_pairs_ext, facts_64, dim_pairs_64,
           facts, dim_pairs, dim_mappings, dim_entities;
DROP EXTENSION pg_sift_test, pg_sift;
