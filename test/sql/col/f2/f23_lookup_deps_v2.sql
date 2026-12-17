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

CREATE TABLE dim_entities (
  entity_id int PRIMARY KEY,
  etype text NOT NULL
);
CREATE TABLE dim_mappings (
  id int PRIMARY KEY,
  etype text NOT NULL,
  raw_k1 text NOT NULL,
  raw_k2 text NOT NULL,
  mapped_k1 text,
  mapped_k2 text,
  scope_ids int[]
);
CREATE TABLE facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  doc jsonb NOT NULL
);

CREATE INDEX dim_entities_journal ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX dim_mappings_journal ON dim_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_mappings_key ON dim_mappings (etype, raw_k1, raw_k2);

INSERT INTO dim_entities VALUES
  (1, 'A'),
  (2, 't2'),
  (3, 't3'),
  (4, 't4'),
  (999, 't_unused');

-- Both 'A' and 'B' map ('k1', 's0') to the exact same output ('out_k1', 'out_s0').
INSERT INTO dim_mappings VALUES
  (1, 'A', 'k1', 's0', 'out_k1', 'out_s0', '{}'),
  (2, 'B', 'k1', 's0', 'out_k1', 'out_s0', '{}'),
  (3, 't2', 'k2', 's0', 'out_k2', 'out_s2', '{}'),
  (4, 't3', 'k3', 's0', 'out_k3', 'out_s3', '{}'),
  (5, 't4', 'k4', 's0', 'out_k4', 'out_s4', '{}'),
  (999, 't_unused', 'k_unused', 's0', 'out_u', 'out_su', '{}');

-- 4 daily base parts, 1 granule (128 rows) per part = 512 rows total.
-- Part g (0..3) holds exclusively entity_id = g + 1.
INSERT INTO facts (id, entity_id, event_date, doc)
SELECT i,
       1 + (i - 1) / 128,
       DATE '2025-02-01' + ((i - 1) / 128),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('raw_k1', 'k' || (1 + (i - 1) / 128), 'raw_k2', 's0',
                            'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (i % 5) + 1.0)
       ))
FROM generate_series(1, 512) i;

VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings, facts;

CREATE INDEX facts_col ON facts USING sift_col
  (event_date, entity_id, id, doc)
WITH (key_order = 'entity_id, event_date',
      time_slice = '1 day',
      paths = 'doc.mapped astext, doc.items[]{raw_k1 astext, raw_k2 astext, pol astext, score float8}',
      preagg = 'off',
      track_changes = 'ctid');

SELECT $$entity_id -> dim_entities(entity_id, etype) | dim_mappings(etype, raw_k1=raw_k1, raw_k2=raw_k2) -> (mapped_k1, mapped_k2) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_k1 IS NOT NULL bypass doc.mapped$$ AS lookup \gset

CREATE INDEX facts_pa ON facts USING sift_preagg (entity_id)
WITH (unnest = 'doc.items', dims = 'mapped_k1, mapped_k2',
      measures = 'avg(score), count(score), per_fact',
      element_enum = 'pol', granularity = 'granule', refresh = 'manual',
      list_lookup = :'lookup');

SELECT $$
WITH items AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id, m.k1, m.k2, m.score
  FROM facts f
  JOIN dim_entities e ON e.entity_id = f.entity_id
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_k1 ELSE lm.mapped_k1 END AS k1,
           CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_k2 ELSE lm.mapped_k2 END AS k2,
           it.score
    FROM LATERAL (
      SELECT raw_k1 AS src_k1, raw_k2 AS src_k2, pol, score
      FROM jsonb_to_recordset(f.doc -> 'items') AS it(raw_k1 text, raw_k2 text, pol text, score float8)
      WHERE it.score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT mapped_k1, mapped_k2
      FROM dim_mappings
      WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_k1 IS NOT NULL
        AND dim_mappings.etype = e.etype
        AND dim_mappings.raw_k1 = it.src_k1
        AND dim_mappings.raw_k2 = it.src_k2
        AND NOT jsonb_exists(f.doc, 'mapped')
      LIMIT 1
    ) lm ON true
  ) m ON true
  WHERE m.k1 IS NOT NULL
)
SELECT a.entity_id, a.k1, a.k2, round(avg(a.score)::numeric, 6) AS avg_score, count(DISTINCT a.id) AS total_n
FROM (
  SELECT id, entity_id, k1, k2, avg(score) AS score
  FROM items
  GROUP BY id, entity_id, k1, k2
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

SELECT 'initial',
       pg_temp.derived_clean('facts_pa') AS clean,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 4 AS all_stored;

-- 1. Route-safe recertification: entity 1 moves from A -> B with equal output ('out_k1', 'out_s0').
-- Refresh must update stored dependencies so a later edit to B invalidates granule 0.
UPDATE dim_entities SET etype = 'B' WHERE entity_id = 1;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT 'route_a_to_b_equal_out',
       (SELECT value = 0 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS zero_rescan,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 4 AS all_stored;

-- 2. Now edit mapping B: must catch granule 0 (128 rows) and match exact EXCEPT ALL parity.
CREATE TEMP TABLE pa_parts_before AS SELECT part_gen FROM sift.parts('facts_pa');
UPDATE dim_mappings SET mapped_k2 = 'out_s0_from_B' WHERE id = 2;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT 'edit_b_after_reroute',
       (SELECT value <= 128 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS one_granule,
       (SELECT count(*) = 1 FROM (SELECT part_gen FROM sift.parts('facts_pa') EXCEPT SELECT part_gen FROM pa_parts_before) d) AS one_part_rewritten,
       (SELECT count(*) = 3 FROM (SELECT part_gen FROM sift.parts('facts_pa') INTERSECT SELECT part_gen FROM pa_parts_before) k) AS rest_kept,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 4 AS all_stored;

-- 3. KJRN v2 explicit before/after capture on mapping key move (B -> C -> B).
TRUNCATE pa_parts_before;
INSERT INTO pa_parts_before SELECT part_gen FROM sift.parts('facts_pa');
UPDATE dim_mappings SET etype = 'C' WHERE id = 2;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT 'kjrn_v2_map_move_away',
       (SELECT value <= 128 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS one_granule,
       (SELECT count(*) = 3 FROM (SELECT part_gen FROM sift.parts('facts_pa') INTERSECT SELECT part_gen FROM pa_parts_before) k) AS rest_kept,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 4 AS all_stored;

TRUNCATE pa_parts_before;
INSERT INTO pa_parts_before SELECT part_gen FROM sift.parts('facts_pa');
UPDATE dim_mappings SET etype = 'B' WHERE id = 2;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT 'kjrn_v2_map_move_back',
       (SELECT value <= 128 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS one_granule,
       (SELECT count(*) = 3 FROM (SELECT part_gen FROM sift.parts('facts_pa') INTERSECT SELECT part_gen FROM pa_parts_before) k) AS rest_kept,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 4 AS all_stored;

-- 4. KJRN v2 explicit before/after capture on entity primary key move (2 -> 500 -> 2).
TRUNCATE pa_parts_before;
INSERT INTO pa_parts_before SELECT part_gen FROM sift.parts('facts_pa');
UPDATE dim_entities SET entity_id = 500 WHERE entity_id = 2;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT 'kjrn_v2_entity_pk_move_away',
       (SELECT value <= 128 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS one_granule,
       (SELECT count(*) = 3 FROM (SELECT part_gen FROM sift.parts('facts_pa') INTERSECT SELECT part_gen FROM pa_parts_before) k) AS rest_kept,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') >= 3 AS stored_ok;

TRUNCATE pa_parts_before;
INSERT INTO pa_parts_before SELECT part_gen FROM sift.parts('facts_pa');
UPDATE dim_entities SET entity_id = 2 WHERE entity_id = 500;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT 'kjrn_v2_entity_pk_move_back',
       (SELECT value <= 128 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS one_granule,
       (SELECT count(*) = 3 FROM (SELECT part_gen FROM sift.parts('facts_pa') INTERSECT SELECT part_gen FROM pa_parts_before) k) AS rest_kept,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 4 AS all_stored;

-- 5. Predicate-only change & unreferenced edit.
TRUNCATE pa_parts_before;
INSERT INTO pa_parts_before SELECT part_gen FROM sift.parts('facts_pa');
UPDATE dim_mappings SET scope_ids = '{7}' WHERE id = 4;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT 'kjrn_v2_predicate_change',
       (SELECT value <= 128 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS one_granule,
       (SELECT count(*) = 3 FROM (SELECT part_gen FROM sift.parts('facts_pa') INTERSECT SELECT part_gen FROM pa_parts_before) k) AS rest_kept,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 4 AS all_stored;

TRUNCATE pa_parts_before;
INSERT INTO pa_parts_before SELECT part_gen FROM sift.parts('facts_pa');
UPDATE dim_mappings SET mapped_k2 = 'out_su_v2' WHERE id = 999;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT 'kjrn_v2_unreferenced_edit',
       (SELECT value = 0 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS zero_rescan,
       NOT EXISTS (SELECT part_gen FROM sift.parts('facts_pa') EXCEPT SELECT part_gen FROM pa_parts_before) AS zero_rewrites,
       pg_temp.except_all_parity(:'parity_q') AS parity,
       pg_temp.stored_granules(:'parity_q') = 4 AS all_stored;

SELECT 'final_check',
       pg_temp.derived_clean('facts_pa') AS pa_clean,
       pg_temp.derived_clean('dim_entities_journal') AS ent_clean,
       pg_temp.derived_clean('dim_mappings_journal') AS map_clean;

SELECT count(*) = 11 AND min(backend_visits) > 0 AS deps_v2_phases_visited
FROM sift._test_phases()
WHERE phase_id = 'col.lookup.deps_v2' AND unit = 'count' AND resource_id IN (
    'deps_copy_slot.visits', 'deps_encode_refs.visits',
    'deps_pool_parse.visits', 'deps_pooled_refs_validate.visits',
    'deps_ref_iter_next.visits', 'deps_replay_refs.visits',
    'deps_sec_serialize.visits', 'deps_sec_validate.visits',
    'sorted_i64_contains.visits', 'varint_get.visits', 'varint_put.visits'
  );

DROP TABLE facts, dim_mappings, dim_entities;
DROP EXTENSION pg_sift_test, pg_sift;
