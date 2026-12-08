\pset format unaligned
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE t_entities (entity_id int PRIMARY KEY, etype text);
CREATE TABLE t_rules (
  id int PRIMARY KEY, etype text, cat text, sub text,
  mapped_cat text, mapped_sub text, scope_ids int[],
  active bool NOT NULL DEFAULT true, pad text
);
CREATE TABLE t_facts (id int PRIMARY KEY, entity_id int, event_date date, doc jsonb);

INSERT INTO t_entities
SELECT g, CASE WHEN g % 1000 = 0 THEN NULL WHEN g % 2 = 0 THEN 'a' ELSE 'b' END
-- Exceeds the former 65536 entity cap to verify indexed entity probing without skipping.
FROM generate_series(1, 70000) g;

-- Pad lookup table past 128 heap pages so only matched btrees or the raised heap fallback succeed.
INSERT INTO t_rules
SELECT g, 'filler', 'fcat_' || g, 'fsub_' || g, 'fmapped', 'fsub', '{}'::int[], true, repeat('p', 500)
FROM generate_series(1, 2000) g;
INSERT INTO t_rules VALUES
  (2001, 'a', 'x', 'u', 'm_ax', 's_u', NULL, true, ''),
  (2002, 'a', 'y', 'v', 'm_ay', 's_v', '{}', true, ''),
  (2003, 'a', 'x', 'u', 'inactive', 'bad', '{}', false, ''),
  (2004, 'a', 'x', 'u', 'scoped', 'bad', '{7}', true, ''),
  (2005, 'a', 'x', 'u', NULL, 'bad', '{}', true, ''),
  (2006, 'b', 'x', 'u', 'm_bx', 's_u', '{}', true, ''),
  (2007, 'b', 'y', 'v', 'm_by', 's_v', NULL, true, '');

CREATE INDEX t_entities_journal ON t_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX t_rules_journal ON t_rules USING sift_col (id) WITH (track_changes = 'id');
CREATE UNIQUE INDEX t_rules_expr_idx
  ON t_rules (COALESCE(scope_ids, '{}'::int[]), etype, cat, sub)
  WHERE mapped_cat IS NOT NULL AND active;

INSERT INTO t_facts
SELECT g,
       CASE WHEN g % 40 = 0 THEN 999999
            WHEN g % 40 = 1 THEN 1000
            WHEN g % 2 = 0 THEN 69990 + (g % 8)
            ELSE 1 + (g % 8) END,
       DATE '2025-01-01' + (g % 60),
       CASE WHEN g % 30 = 0 THEN
         jsonb_build_object('mapped', true, 'items', jsonb_build_array(
           jsonb_build_object('cat', 'raw_cat', 'sub', CASE WHEN g % 60 = 0 THEN NULL ELSE 'raw_sub' END, 'pol', 'p', 'score', 8)))
       ELSE
         jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('cat', 'x', 'sub', 'u', 'pol', 'p', 'score', 6 + (g % 4)),
           jsonb_build_object('cat', 'y', 'sub', 'v', 'pol', 'n', 'score', 4 + (g % 4))))
       END
FROM generate_series(1, 320) g;

VACUUM (FREEZE, ANALYZE) t_entities, t_rules, t_facts;

CREATE FUNCTION pg_temp.derived(regclass)
  RETURNS TABLE(cat text, facts bigint, score double precision, bins int[], current boolean, has_enum boolean)
  AS '$libdir/pg_sift', 'sift_test_derived_list' LANGUAGE C STRICT;

CREATE FUNCTION pg_temp.derived(regclass, paired bool)
  RETURNS TABLE(cat text, facts bigint, score double precision, bins int[], current boolean, has_enum boolean, sub text)
  AS '$libdir/pg_sift', 'sift_test_derived_list' LANGUAGE C STRICT;

CREATE FUNCTION pg_temp.ground_truth(paired bool)
  RETURNS TABLE(cat text, sub text, facts bigint, score double precision) LANGUAGE sql AS $$
  SELECT cat, sub, count(DISTINCT id) AS facts, round(sum(avg_score)::numeric, 6)::float8 AS score
  FROM (
    SELECT f.id,
           CASE WHEN jsonb_exists(f.doc, 'mapped') THEN i.cat ELSE r.mapped_cat END AS cat,
           CASE WHEN paired THEN CASE WHEN jsonb_exists(f.doc, 'mapped') THEN i.sub ELSE r.mapped_sub END END AS sub,
           avg(i.score) AS avg_score
    FROM t_facts f
    LEFT JOIN t_entities e ON e.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS i(cat text, sub text, score float8)
    LEFT JOIN t_rules r
      ON NOT jsonb_exists(f.doc, 'mapped')
     AND r.etype = e.etype AND r.cat = i.cat AND r.sub = i.sub
     AND COALESCE(r.scope_ids, '{}'::int[]) = '{}'::int[]
     AND r.mapped_cat IS NOT NULL AND r.active
    WHERE i.score IS NOT NULL
    GROUP BY f.id, 2, 3
  ) s
  GROUP BY cat, sub;
$$;

CREATE FUNCTION pg_temp.check_derived(label text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  problems int;
  mismatches int;
  all_current bool;
BEGIN
  SELECT count(*) INTO problems FROM sift.check('t_facts_col');
  WITH outputs(paired) AS (VALUES (false), (true)),
  actual AS (
    SELECT paired, cat, sub, sum(facts)::bigint AS facts, round(sum(score)::numeric, 6)::float8 AS score, bool_and(current) AS current
    FROM outputs CROSS JOIN LATERAL pg_temp.derived('t_facts_col', paired) GROUP BY paired, cat, sub
  ),
  expected AS (
    SELECT paired, t.* FROM outputs CROSS JOIN LATERAL pg_temp.ground_truth(paired) t
  ),
  observed AS (SELECT paired, cat, sub, facts, score FROM actual),
  diff AS ((TABLE observed EXCEPT TABLE expected) UNION ALL (TABLE expected EXCEPT TABLE observed))
  SELECT (SELECT bool_and(current) FROM actual), (SELECT count(*) FROM diff) INTO all_current, mismatches;
  IF problems <> 0 OR coalesce(all_current, false) = false OR mismatches <> 0 THEN
    RAISE EXCEPTION '% failed: problems=%, current=%, mismatches=%', label, problems, all_current, mismatches;
  END IF;
  RETURN label || ': ok';
END $$;

\set paths 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}'
SELECT $$doc.items: entity_id -> t_entities(entity_id, etype) | t_rules(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL AND active bypass doc.mapped$$ AS lookup \gset

-- 1. Expression leading-column + partial lookup btree with 70,000 entities (>65,536).
SELECT pg_relation_size('t_rules') / 8192 > 128 AS lookup_over_128_pages;
CREATE INDEX t_facts_col ON t_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (key_order = 'entity_id, event_date', paths = :'paths', buckets = 'doc.items[].score: [5, 8]', list_lookup = :'lookup');
SELECT pg_temp.check_derived('expr_partial_btree_70k');

-- Verify indexed entity and lookup probing read far fewer blocks than sequential scans.
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT coalesce(pg_stat_get_blocks_fetched('t_entities'::regclass), 0) AS before_ent,
       coalesce(pg_stat_get_blocks_fetched('t_rules'::regclass), 0) AS before_rules \gset
REINDEX INDEX t_facts_col;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT (coalesce(pg_stat_get_blocks_fetched('t_entities'::regclass), 0) - :before_ent)
       < (pg_relation_size('t_entities'::regclass) / 8192) / 2 AS indexed_entity_probe,
       (coalesce(pg_stat_get_blocks_fetched('t_rules'::regclass), 0) - :before_rules)
       < (pg_relation_size('t_rules'::regclass) / 8192) / 2 AS indexed_lookup_probe;
SELECT pg_temp.check_derived('reindex_expr_partial');

-- 2. Partial-key prefix btree (cat, sub) without leading etype.
DROP INDEX t_rules_expr_idx;
CREATE INDEX t_rules_prefix_idx ON t_rules (cat, sub);
REINDEX INDEX t_facts_col;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_numscans('t_rules_prefix_idx'::regclass) > 0 AS prefix_index_scanned;
SELECT pg_temp.check_derived('prefix_btree');

-- 3. Boolean leading-column btree (active, etype, cat, sub).
DROP INDEX t_rules_prefix_idx;
CREATE INDEX t_rules_bool_idx ON t_rules (active, etype, cat, sub);
REINDEX INDEX t_facts_col;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_numscans('t_rules_bool_idx'::regclass) > 0 AS bool_index_scanned;
SELECT pg_temp.check_derived('bool_leading_btree');

-- 4. No usable lookup btree on a >128-page lookup table (within 1024-page fallback).
DROP INDEX t_rules_bool_idx;
REINDEX INDEX t_facts_col;
SELECT pg_temp.check_derived('no_btree_over_128_pages');

-- 5. A parallel build completes more than one entity prefetch batch in a single granule.
SET sift.test_limits = 'f2_granule_rows=2048';
ALTER TABLE t_facts SET (parallel_workers = 1);
INSERT INTO t_facts
SELECT 1000 + g, 1 + ((g * 83) % 70000), DATE '2025-03-01' + (g % 30),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'x', 'sub', 'u', 'pol', 'p', 'score', 7)))
FROM generate_series(1, 20000) g;
VACUUM (FREEZE, ANALYZE) t_facts;
CREATE FUNCTION pg_temp.entity_batches() RETURNS int
  AS '$libdir/pg_sift', 'sift_test_entity_batches' LANGUAGE C;
-- Unusable candidates can contain expressions that fail during constant folding.
CREATE FUNCTION pg_temp.index_probe_ok(int) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$
BEGIN
  IF current_setting('lookup_scale.reject_index_probe') = 'on' THEN
    RAISE EXCEPTION 'cannot fold candidate index expression'
      USING ERRCODE = CASE WHEN $1 < 3 THEN 'XX000' ELSE 'P0001' END;
  END IF;
  RETURN true;
END $$;
SET lookup_scale.reject_index_probe = 'off';
CREATE INDEX t_rules_expr_idx
  ON t_rules (COALESCE(scope_ids, '{}'::int[]), cat, sub, (pg_temp.index_probe_ok(1)))
  WHERE mapped_cat IS NOT NULL AND active;
CREATE INDEX t_rules_unrelated_idx ON t_rules (id, (pg_temp.index_probe_ok(1))) WHERE pg_temp.index_probe_ok(2);
CREATE INDEX t_rules_unusable_expr_idx ON t_rules ((pg_temp.index_probe_ok(3)), cat);
CREATE INDEX t_rules_unusable_partial_idx ON t_rules (cat) WHERE pg_temp.index_probe_ok(4);
CREATE INDEX t_rules_dup_key_idx ON t_rules (cat, (pg_temp.index_probe_ok(1)), cat);
CREATE COLLATION pg_temp.lookup_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE INDEX t_rules_nondet_key_idx ON t_rules (cat, (pg_temp.index_probe_ok(1)), sub COLLATE pg_temp.lookup_ci);
SET lookup_scale.reject_index_probe = 'on';
SET max_parallel_maintenance_workers = 2;
REINDEX INDEX t_facts_col;
DROP INDEX t_rules_unrelated_idx, t_rules_unusable_expr_idx, t_rules_unusable_partial_idx, t_rules_dup_key_idx, t_rules_nondet_key_idx;
SET lookup_scale.reject_index_probe = 'off';
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT current_setting('sift.test_col_workers')::int > 0 AS parallel_workers_launched,
       pg_temp.entity_batches() > 1 AS prefetched_multiple_batches,
       pg_stat_get_numscans('t_rules_expr_idx'::regclass) > 0 AS trailing_expression_index_scanned;
SET max_parallel_maintenance_workers = 0;
SELECT pg_temp.check_derived('parallel_batch_20000_entities');
SET sift.test_limits = 'f2_granule_rows=128';

-- 6. Dead tuples in both entity and lookup btrees (exercises scan_cx cleanup + MVCC invalidation).
DELETE FROM t_entities WHERE entity_id IN (2, 3, 69992);
UPDATE t_rules SET mapped_cat = 'm_ax_v2' WHERE id = 2001;
SELECT NOT bool_and(current) AS stale_after_dml FROM pg_temp.derived('t_facts_col');
REINDEX INDEX t_facts_col;
SELECT pg_temp.check_derived('after_dead_tuples_dml');

-- 7. Duplicate qualifying rule suppresses the derived section cleanly via non-unique prefix btree.
DROP INDEX t_rules_expr_idx;
CREATE INDEX t_rules_prefix_idx ON t_rules (cat, sub);
INSERT INTO t_rules VALUES (2008, 'b', 'x', 'u', 'dup_bx', 's_u', '{}', true, '');
REINDEX INDEX t_facts_col;
SELECT count(*) = 0 AS suppressed_on_duplicate FROM pg_temp.derived('t_facts_col');
SELECT count(*) = 0 AS check_clean_after_dup FROM sift.check('t_facts_col');
DELETE FROM t_rules WHERE id = 2008;
REINDEX INDEX t_facts_col;
SELECT pg_temp.check_derived('restored_after_dup_delete');

DROP TABLE t_facts, t_rules, t_entities;

-- 8. Full-entity heap fallback (non-btree unique entity index) never evicts 4-way colliding keys.
CREATE TABLE t_ent_nb (entity_id int NOT NULL, etype text NOT NULL);
INSERT INTO t_ent_nb SELECT g, 'a' FROM generate_series(1, 35000) g;
CREATE UNIQUE INDEX t_ent_nb_uq ON t_ent_nb USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE TABLE t_rul_nb (id int PRIMARY KEY, etype text, cat text, mapped text);
INSERT INTO t_rul_nb VALUES (1, 'a', 'x', 'ok');
CREATE INDEX t_rul_nb_j ON t_rul_nb USING sift_col (id) WITH (track_changes = 'id');
CREATE TABLE t_fac_nb (id int PRIMARY KEY, entity_id int NOT NULL, doc jsonb);
INSERT INTO t_fac_nb SELECT g, g, '{"items":[{"cat":"x","score":5}]}'
FROM unnest(ARRAY[241, 17160, 23668, 29224, 32275, 34909]) g;
VACUUM ANALYZE t_ent_nb, t_rul_nb, t_fac_nb;
CREATE INDEX t_fac_nb_col ON t_fac_nb USING sift_col (id, entity_id, doc)
  WITH (paths = 'doc.items[]{cat astext, score float8}',
        list_lookup = 'doc.items: entity_id -> t_ent_nb(entity_id, etype) | t_rul_nb(etype, cat=cat) -> (mapped)');
SELECT cat, sum(facts) FROM pg_temp.derived('t_fac_nb_col') GROUP BY cat ORDER BY cat NULLS LAST;
DROP TABLE t_fac_nb, t_rul_nb, t_ent_nb;

-- 9. A wide entity spans granules, and the two outputs of one rule exceed the lookup cache together.
SET sift.test_limits = 'f2_granule_rows=8';
CREATE TABLE wide_entities (id int PRIMARY KEY, kind text);
CREATE TABLE wide_rules (id int PRIMARY KEY, kind text, raw text, mapped_cat text, mapped_sub text);
CREATE TABLE wide_facts (id int PRIMARY KEY, entity_id int, doc jsonb);
INSERT INTO wide_entities VALUES (1, repeat('e', 17 * 1024 * 1024)), (2, 'small');
INSERT INTO wide_rules VALUES (1, 'small', 'k', repeat('a', 17 * 1024 * 1024), repeat('b', 17 * 1024 * 1024));
INSERT INTO wide_facts SELECT g, 1, '{"items":[{"raw":"kmissing","score":5}]}' FROM generate_series(1, 20) g;
INSERT INTO wide_facts SELECT 20 + g, 2, '{"items":[{"raw":"k","score":5}]}' FROM generate_series(1, 4) g;
CREATE INDEX wide_entities_journal ON wide_entities USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX wide_rules_journal ON wide_rules USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX wide_rule_probe ON wide_rules (raw);
VACUUM (FREEZE, ANALYZE) wide_entities, wide_rules, wide_facts;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_numscans('wide_entities_pkey'::regclass) AS entity_scans_before \gset
CREATE INDEX wide_facts_col ON wide_facts USING sift_col (id, entity_id, doc)
  WITH (key_order = 'entity_id, id', paths = 'doc.items[]{raw astext, score float8}',
        list_lookup = 'doc.items: entity_id -> wide_entities(id, kind) | wide_rules(kind, raw=raw) -> (mapped_cat, mapped_sub) where raw ~ ''^k'' AND mapped_cat ~ ''^a''');
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_numscans('wide_entities_pkey'::regclass) - :entity_scans_before BETWEEN 2 AND 3 AS wide_entity_reused,
       pg_stat_get_numscans('wide_rule_probe'::regclass) = 5 AS oversized_outputs_probed;
SELECT sum(facts) = 4 AS wide_outputs_preserved FROM pg_temp.derived('wide_facts_col', true)
WHERE octet_length(cat) = 17 * 1024 * 1024 AND octet_length(sub) = 17 * 1024 * 1024;

UPDATE wide_rules SET mapped_cat = repeat('a', 32 * 1024 * 1024 - 4), mapped_sub = 'short';
REINDEX INDEX wide_facts_col;
SELECT sum(facts) = 4 AS limit_indexed_output_preserved FROM pg_temp.derived('wide_facts_col', true)
WHERE octet_length(cat) = 32 * 1024 * 1024 - 4 AND sub = 'short';
UPDATE wide_rules SET mapped_cat = repeat('a', 32 * 1024 * 1024);
REINDEX INDEX wide_facts_col;
SELECT count(*) = 0 AS oversized_indexed_output_skipped FROM pg_temp.derived('wide_facts_col');
UPDATE wide_rules SET mapped_cat = repeat('a', 64 * 1024 * 1024);
SELECT pg_column_size(mapped_cat) < 1024 * 1024 AS oversized_indexed_output_compressed FROM wide_rules;
SELECT reltoastrelid AS rules_toast FROM pg_class WHERE oid = 'wide_rules'::regclass \gset
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_blocks_fetched(:rules_toast) AS before_output_toast \gset
REINDEX INDEX wide_facts_col;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_blocks_fetched(:rules_toast) = :before_output_toast AS oversized_indexed_output_toast_unread,
       count(*) = 0 AS compressed_indexed_output_skipped FROM pg_temp.derived('wide_facts_col');

UPDATE wide_rules SET mapped_cat = 'a';
INSERT INTO wide_rules VALUES (2, repeat('e', 64 * 1024 * 1024), 'k', 'a', 'short');
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_blocks_fetched(:rules_toast) AS before_residual_toast \gset
REINDEX INDEX wide_facts_col;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_blocks_fetched(:rules_toast) = :before_residual_toast AS oversized_residual_toast_unread,
       sum(facts) FILTER (WHERE cat = 'a') = 4 AS matching_indexed_output_preserved FROM pg_temp.derived('wide_facts_col');
DELETE FROM wide_rules WHERE id = 2;
UPDATE wide_entities SET kind = repeat('e', 64 * 1024 * 1024) WHERE id = 1;
REINDEX INDEX wide_facts_col;
SELECT count(*) = 0 AS oversized_indexed_entity_skipped FROM pg_temp.derived('wide_facts_col');
UPDATE wide_entities SET kind = repeat('e', 17 * 1024 * 1024) WHERE id = 1;

-- The fallback can keep a wide entity and a wide output within their respective budgets.
SELECT pg_get_indexdef('wide_facts_col'::regclass) AS wide_build \gset
DROP INDEX wide_facts_col;
ALTER TABLE wide_entities DROP CONSTRAINT wide_entities_pkey;
CREATE UNIQUE INDEX wide_entities_unique ON wide_entities USING sift_col (id);
DROP INDEX wide_rule_probe;
UPDATE wide_rules SET mapped_cat = repeat('a', 17 * 1024 * 1024);
:wide_build;
SELECT sum(facts) = 4 AS wide_heap_output_preserved FROM pg_temp.derived('wide_facts_col', true)
WHERE octet_length(cat) = 17 * 1024 * 1024 AND sub = 'short';
UPDATE wide_rules SET mapped_cat = repeat('a', 32 * 1024 * 1024 - 4);
UPDATE wide_entities SET kind = repeat('e', 3 * 1024 * 1024) WHERE id = 2;
UPDATE wide_rules SET kind = repeat('e', 3 * 1024 * 1024) WHERE id = 1;
REINDEX INDEX wide_facts_col;
SELECT sum(facts) = 4 AS limit_heap_output_with_wide_key_preserved FROM pg_temp.derived('wide_facts_col', true)
WHERE octet_length(cat) = 32 * 1024 * 1024 - 4 AND sub = 'short';
INSERT INTO wide_rules SELECT g, 'small', 'k' || g, 'a', 'short' FROM generate_series(2, 15001) g;
REINDEX INDEX wide_facts_col;
SELECT count(*) = 0 AS heap_cache_overhead_counted FROM pg_temp.derived('wide_facts_col');
DELETE FROM wide_rules WHERE id > 1;
UPDATE wide_entities SET kind = 'small' WHERE id = 2;
UPDATE wide_rules SET kind = 'small', mapped_cat = repeat('a', 32 * 1024 * 1024);
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_blocks_fetched(:rules_toast) AS before_heap_output_toast \gset
REINDEX INDEX wide_facts_col;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_blocks_fetched(:rules_toast) = :before_heap_output_toast AS oversized_heap_output_toast_unread,
       count(*) = 0 AS oversized_heap_output_skipped FROM pg_temp.derived('wide_facts_col');
UPDATE wide_rules SET mapped_cat = 'a';
INSERT INTO wide_rules VALUES (2, 'small', repeat('k', 128 * 1024 * 1024), 'a', 'short');
SELECT pg_column_size(raw) < 2 * 1024 * 1024 AS oversized_heap_key_compressed FROM wide_rules WHERE id = 2;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_blocks_fetched(:rules_toast) AS before_key_toast \gset
REINDEX INDEX wide_facts_col;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_blocks_fetched(:rules_toast) = :before_key_toast AS oversized_heap_key_toast_unread,
       count(*) = 0 AS oversized_heap_key_skipped FROM pg_temp.derived('wide_facts_col');
DELETE FROM wide_rules WHERE id = 2;
INSERT INTO wide_rules SELECT 2, kind, 'kmissing', 'a wide entity', 'short' FROM wide_entities WHERE id = 1;
REINDEX INDEX wide_facts_col;
SELECT sum(facts) = 20 AS wide_heap_entity_preserved FROM pg_temp.derived('wide_facts_col', true)
WHERE cat = 'a wide entity';
DELETE FROM wide_rules WHERE id = 2;
UPDATE wide_entities SET kind = repeat('e', 64 * 1024 * 1024) WHERE id = 1;
REINDEX INDEX wide_facts_col;
SELECT count(*) = 0 AS oversized_heap_entity_skipped FROM pg_temp.derived('wide_facts_col');

DROP INDEX wide_facts_col;
DELETE FROM wide_facts WHERE id <= 20;
DELETE FROM wide_entities WHERE id = 1;
ALTER TABLE wide_rules ADD COLUMN payload text;
UPDATE wide_rules SET payload = repeat('p', 64 * 1024 * 1024);
INSERT INTO wide_rules (id, kind, raw, mapped_cat, mapped_sub) VALUES (2, 'small', 'k', 'null payload', 'short');
CREATE INDEX wide_rule_probe ON wide_rules (raw);
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_blocks_fetched(:rules_toast) AS before_payload_toast \gset
SELECT pg_stat_get_numscans('wide_rule_probe'::regclass) AS before_payload_probe \gset
CREATE INDEX wide_facts_col ON wide_facts USING sift_col (id, entity_id, doc)
  WITH (key_order = 'entity_id, id', paths = 'doc.items[]{raw astext, score float8}',
        list_lookup = 'doc.items: entity_id -> wide_entities(id, kind) | wide_rules(kind, raw=raw) -> (mapped_cat, mapped_sub) where (payload COLLATE "C") IS NOT NULL');
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_numscans('wide_rule_probe'::regclass) > :before_payload_probe AS null_test_rule_index_scanned;
SELECT coalesce(sum(facts), 0) = 4 AS indexed_null_test_preserved
FROM pg_temp.derived('wide_facts_col', true) WHERE cat = 'a' AND sub = 'short';
DROP INDEX wide_rule_probe;
REINDEX INDEX wide_facts_col;
SELECT coalesce(sum(facts), 0) = 4 AS heap_null_test_preserved
FROM pg_temp.derived('wide_facts_col', true) WHERE cat = 'a' AND sub = 'short';
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_blocks_fetched(:rules_toast) = :before_payload_toast AS null_test_toast_unread;
DROP TABLE wide_facts, wide_rules, wide_entities;
