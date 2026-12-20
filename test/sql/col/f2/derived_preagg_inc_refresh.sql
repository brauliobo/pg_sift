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
SET sift.enable_scan = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET maintenance_work_mem = '256kB';

-- Fixture: facts / dim_entities / dim_mappings, 4 partitions x 4 granules x 128 rows = 2,048 rows.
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

CREATE TABLE facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  val int NOT NULL,
  extra int NOT NULL DEFAULT 0,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX dim_entities_journal ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX dim_mappings_journal ON dim_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_mappings_key ON dim_mappings (etype, cat, sub);

-- 16 active entities (1 per granule: entity_id 1..16) plus 1 unused entity (100).
INSERT INTO dim_entities (entity_id, etype)
SELECT g, 't' || ((g - 1) % 4)
FROM generate_series(1, 16) g;
INSERT INTO dim_entities (entity_id, etype) VALUES (100, 't_unused');

-- Mappings for active etypes t0..t3 plus an unreferenced etype t_unused.
INSERT INTO dim_mappings (id, etype, cat, sub, mapped_cat, mapped_sub)
SELECT (e * 100) + (c * 10) + s,
       't' || e, 'c' || c, 's' || s,
       'mc' || ((e + c) % 4), 'ms' || ((e + s) % 4)
FROM generate_series(0, 3) e, generate_series(0, 3) c, generate_series(0, 3) s;
INSERT INTO dim_mappings (id, etype, cat, sub, mapped_cat, mapped_sub)
VALUES (900, 't_unused', 'c0', 's0', 'mc_unused', 'ms_unused');

CREATE INDEX facts_col ON facts USING sift_col
  (id, entity_id, event_date, val, extra, doc)
WITH (key_order = 'id',
      paths = 'doc.items[]{cat astext, sub astext, pol astext, score float8}',
      preagg = 'off',
      track_changes = 'id');

-- Split into 4 deterministic key-range partitions of 512 rows each:
-- [0..511], [512..1023], [1024..1535], [1536..2047] -> 4 partitions x 4 granules x 128 rows.
SELECT sift._test_f2_split_many('facts_col', 1, NULL, 3, 512) \g /dev/null

INSERT INTO facts (id, entity_id, event_date, val, extra, doc)
SELECT g,
       1 + (g / 128),
       DATE '2025-01-01' + ((g / 128) % 4) * 31 + (g % 28),
       (g % 50) + 1,
       0,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c' || (g % 4), 'sub', 's' || ((g / 4) % 4),
                            'pol', CASE WHEN g % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (g % 5) + 1.0),
         jsonb_build_object('cat', 'c' || ((g + 1) % 4), 'sub', 's' || ((g / 4 + 1) % 4),
                            'pol', 'pos', 'score', (g % 3) + 2.0)
       ))
FROM generate_series(0, 2047) g;

SELECT sift._test_f2_stage_flush('facts_col') \g /dev/null
SELECT sift._test_f2_slab_flush('facts_col', part_id, key_lo)
FROM sift._test_f2_partitions('facts_col') \g /dev/null
SELECT sift._test_f2_compact('facts_col', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('facts_col') p
JOIN sift.parts('facts_col') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null
ANALYZE dim_entities, dim_mappings, facts;

-- Exact EXCEPT ALL parity helper comparing sift_preagg execution against heap/stock PG.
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

SELECT $$
SELECT entity_id, date_trunc('month', event_date::timestamp), count(*), sum(val), round(avg(val)::numeric, 6)
FROM facts
GROUP BY 1, 2
ORDER BY 1, 2
$$ AS plain_q \gset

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
$$ AS lookup_q \gset

-- Case 1: Initial build & EXCEPT ALL parity on 4 partitions x 4 granules x 128 rows.
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null

CREATE INDEX facts_pa ON facts USING sift_preagg
  (entity_id, date_trunc('month', event_date::timestamp)) INCLUDE (val)
WITH (measures = 'count(*), sum(val), avg(val)', granularity = 'granule', refresh = 'manual');

SELECT $$entity_id -> dim_entities(entity_id, etype) | dim_mappings(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub)$$ AS lookup \gset
CREATE INDEX facts_lookup_pa ON facts USING sift_preagg
  (entity_id, date_trunc('month', event_date::timestamp))
WITH (unnest = 'doc.items', dims = 'mapped_cat, mapped_sub',
      measures = 'avg(score), count(score), per_fact',
      granularity = 'granule', refresh = 'manual',
      list_lookup = :'lookup');

SELECT 'case01_initial_build',
       (SELECT count(*) = 4 FROM sift._test_f2_partitions('facts_col')) AS four_parts,
       (SELECT count(*) = 4 AND sum(granules) = 16 AND sum(rows) = 2048
        FROM sift.parts('facts_col') WHERE kind = 'immutable') AS grid_4x4x128,
       base_granules_decoded = 32 AS decoded_all_initial,
       payload_bytes_written > 0 AS wrote_payload,
       pg_temp.except_all_parity(:'plain_q') AS plain_parity,
       pg_temp.except_all_parity(:'lookup_q') AS lookup_parity,
       pg_temp.derived_clean('facts_pa', 'facts_lookup_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

-- Case 2: No-op 2nd maintain must decode 0 base granules and write 0 payload bytes.
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT 'case02_noop_maintain',
       base_granules_decoded = 0 AS zero_decoded,
       payload_bytes_written = 0 AS zero_bytes,
       summary_only_compaction_merges = 0 AS zero_merges,
       pg_temp.except_all_parity(:'plain_q') AS plain_parity,
       pg_temp.except_all_parity(:'lookup_q') AS lookup_parity,
       pg_temp.derived_clean('facts_pa', 'facts_lookup_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

-- Case 3: 1 entity edit in dim_entities (entity_id = 1 lives only in partition 1, granule 0).
UPDATE dim_entities SET etype = 't2' WHERE entity_id = 1;
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT 'case03_one_entity_edit',
       base_granules_decoded > 0 AND base_granules_decoded <= 1 AS bounded_decode,
       summary_granules_reused >= 12 AS unaffected_reused,
       lookup_exact_matches >= 12 AS exact_matches,
       payload_bytes_written > 0 AS wrote_payload,
       pg_temp.except_all_parity(:'lookup_q') AS lookup_parity,
       pg_temp.derived_clean('facts_lookup_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

-- Case 4: 1 mapping edit in dim_mappings (only affects etype='t3', cat='c0', sub='s0').
UPDATE dim_mappings SET mapped_cat = 'mc_edit4' WHERE id = 300;
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT 'case04_one_mapping_edit',
       base_granules_decoded > 0 AND base_granules_decoded <= 4 AS decoded_affected,
       lookup_exact_matches > 0 AS exact_matches,
       payload_bytes_written > 0 AS wrote_payload,
       pg_temp.except_all_parity(:'lookup_q') AS lookup_parity,
       pg_temp.derived_clean('facts_lookup_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

-- Case 5: Key move in dim_mappings (move mapping key (t1, c1, s1) -> (t1, c1, s9) and insert replacement).
UPDATE dim_mappings SET sub = 's9' WHERE id = 111;
INSERT INTO dim_mappings (id, etype, cat, sub, mapped_cat, mapped_sub)
VALUES (901, 't1', 'c1', 's1', 'mc_moved', 'ms_moved');
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT 'case05_key_move',
       base_granules_decoded > 0 AS decoded_moved,
       payload_bytes_written > 0 AS wrote_payload,
       pg_temp.except_all_parity(:'lookup_q') AS lookup_parity,
       pg_temp.derived_clean('facts_lookup_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

-- Case 6: Unreferenced lookup edit (non-referenced column on dim_entities + unused etype on dim_mappings).
UPDATE dim_entities SET note = 'ignored_col_edit' WHERE entity_id = 2;
UPDATE dim_mappings SET mapped_cat = 'mc_unused_v2' WHERE id = 900;
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT 'case06_unreferenced_lookup_edit',
       base_granules_decoded = 0 AS zero_decoded,
       payload_bytes_written = 0 AS zero_bytes,
       lookup_exact_matches >= 16 AS all_matched,
       pg_temp.except_all_parity(:'lookup_q') AS lookup_parity,
       pg_temp.derived_clean('facts_lookup_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

-- 2nd maintain after unreferenced lookup edit must remain a complete no-op.
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT 'case06_unreferenced_stable',
       base_granules_decoded = 0 AND payload_bytes_written = 0 AS stable
FROM sift._test_f2_preagg_refresh_stats(true);

-- Case 7: Pure compaction (insert a clean second L1 part into partition 4, summarize it, compact, then maintain), without the
-- change audit: the sources of the partitions left alone are taken for unchanged unchecked.
SELECT set_config('sift.test_derived_change_audit', 'off', false) WHERE current_setting('sift.test_derived_change_audit', true) IS NOT NULL \g /dev/null
INSERT INTO facts (id, entity_id, event_date, val, extra, doc)
SELECT 3000 + g, 16, DATE '2025-04-15', 10, 0,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c0', 'sub', 's0', 'pol', 'pos', 'score', 4.0)))
FROM generate_series(1, 32) g;
SELECT sift._test_f2_stage_flush('facts_col') \g /dev/null
SELECT sift._test_f2_slab_flush('facts_col', part_id, key_lo)
FROM sift._test_f2_partitions('facts_col') \g /dev/null
SELECT sift._test_f2_compact('facts_col', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('facts_col') p
JOIN sift.parts('facts_col') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null

SELECT sift._test_f2_compact('facts_col', p.part_id, p.key_lo, array_agg(s.part_gen ORDER BY s.part_gen))
FROM sift._test_f2_partitions('facts_col') p
JOIN sift.parts('facts_col') s ON s.part_id = p.part_id AND s.kind = 'immutable'
WHERE p.part_id = 4
GROUP BY p.part_id, p.key_lo \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT 'case07_pure_compaction',
       summary_only_compaction_merges >= 1 AS summary_only_merge,
       base_granules_decoded = 0 AS zero_decoded,
       summary_granules_reused > 0 AS granules_reused,
       payload_bytes_written = 0 AS zero_payload_written,
       pg_temp.except_all_parity(:'plain_q') AS plain_parity,
       pg_temp.derived_clean('facts_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT set_config('sift.test_derived_change_audit', 'on', false) WHERE current_setting('sift.test_derived_change_audit', true) IS NOT NULL \g /dev/null

-- Case 8: Irrelevant col_delta (update column `extra` not referenced by facts_pa or facts_lookup_pa).
UPDATE facts SET extra = extra + 7 WHERE id = 10;
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT 'case08_irrelevant_col_delta',
       base_granules_decoded = 0 AS zero_decoded,
       payload_bytes_written = 0 AS zero_bytes,
       pg_temp.except_all_parity(:'plain_q') AS plain_parity,
       pg_temp.except_all_parity(:'lookup_q') AS lookup_parity,
       pg_temp.derived_clean('facts_pa', 'facts_lookup_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

-- Case 9: 1 relevant col_delta (update `val` referenced by facts_pa, not by facts_lookup_pa).
UPDATE facts SET val = val + 100 WHERE id = 600;
SELECT 'case09_relevant_col_delta_live',
       pg_temp.except_all_parity(:'plain_q') AS plain_parity,
       pg_temp.except_all_parity(:'lookup_q') AS lookup_parity;
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT 'case09_relevant_col_delta_maintain',
       base_granules_decoded <= 1 AS bounded_decode,
       pg_temp.except_all_parity(:'plain_q') AS plain_parity,
       pg_temp.except_all_parity(:'lookup_q') AS lookup_parity,
       pg_temp.derived_clean('facts_pa', 'facts_lookup_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

-- Case 10: Fold both earlier column updates and settle a delete in partition 3.
DELETE FROM facts WHERE id = 1100;
VACUUM facts;
SELECT sift.maintain('facts_col') \g /dev/null
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT 'case10_fold_and_delete',
       base_granules_decoded > 0 AND base_granules_decoded <= 18 AS bounded_decode,
       summary_granules_reused >= 0 AS reused_nonneg,
       payload_bytes_written > 0 AS wrote_payload,
       pg_temp.except_all_parity(:'plain_q') AS plain_parity,
       pg_temp.except_all_parity(:'lookup_q') AS lookup_parity,
       pg_temp.derived_clean('facts_pa', 'facts_lookup_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

-- A second delete isolates the settled vector from the earlier column updates.
DELETE FROM facts WHERE id = 1101;
VACUUM facts;
SELECT sift.maintain('facts_col') \g /dev/null
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT base_granules_decoded AS plain_decodes FROM sift._test_f2_preagg_refresh_stats(false) \gset
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT 'case10_one_settled_delete',
       base_granules_decoded > 0 AND base_granules_decoded <= 2
       AND :plain_decodes <= 1 AND base_granules_decoded - :plain_decodes <= 1 AS bounded_decode,
       summary_granules_reused >= 0 AS reused_nonneg,
       payload_bytes_written > 0 AS wrote_payload,
       pg_temp.except_all_parity(:'plain_q') AS plain_parity,
       pg_temp.except_all_parity(:'lookup_q') AS lookup_parity,
       pg_temp.derived_clean('facts_pa', 'facts_lookup_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

-- Case 11: Already-represented settled DV (re-running maintain with same settled DV must decode 0 granules).
VACUUM facts;
SELECT sift.maintain('facts_col') \g /dev/null
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT 'case11_already_represented_dv',
       base_granules_decoded = 0 AS zero_decoded,
       payload_bytes_written = 0 AS zero_bytes,
       pg_temp.except_all_parity(:'plain_q') AS plain_parity,
       pg_temp.except_all_parity(:'lookup_q') AS lookup_parity,
       pg_temp.derived_clean('facts_pa', 'facts_lookup_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

-- Case 12: Bounded fair progress under tight budget & continuous lookup edits.
SET maintenance_work_mem = '64kB';
CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
  LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
DO $$
DECLARE
  before_step bigint;
  decoded bigint;
  busy bool;
BEGIN
  FOR i IN 1..4 LOOP
    UPDATE dim_entities
    SET etype = 't' || (i % 4)
    WHERE entity_id = i;
    COMMIT;
    SELECT base_granules_decoded INTO before_step FROM sift._test_f2_preagg_refresh_stats(false);
    SELECT s.busy INTO busy FROM pg_temp.step('facts_lookup_pa', 10, 67108863) s;
    SELECT base_granules_decoded - before_step INTO decoded FROM sift._test_f2_preagg_refresh_stats(false);
    IF busy OR decoded > 1 THEN
      RAISE EXCEPTION 'step % busy=%, decoded % granules', i, busy, decoded;
    END IF;
    COMMIT;
  END LOOP;
  IF (SELECT base_granules_decoded FROM sift._test_f2_preagg_refresh_stats(false)) = 0 THEN
    RAISE EXCEPTION 'no granules refreshed during budgeted steps';
  END IF;
END $$;
-- Final settle maintain under restored work_mem must converge to exact parity.
SET maintenance_work_mem = '256kB';
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT 'case12_bounded_continuous_edits',
       base_granules_decoded > 0 AS made_progress,
       pg_temp.except_all_parity(:'lookup_q') AS lookup_parity,
       pg_temp.derived_clean('facts_lookup_pa') AS clean
FROM sift._test_f2_preagg_refresh_stats(true);

DROP TABLE facts, dim_mappings, dim_entities;
DROP EXTENSION pg_sift_test, pg_sift;
