\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE SCHEMA scope_part_refresh;
SET search_path = scope_part_refresh, public;

-- 400 entities across 16 groups; every group spans all 4 base partitions.
CREATE TABLE dim_entities (entity_id int, group_id int, PRIMARY KEY (entity_id, group_id));
INSERT INTO dim_entities SELECT i, (i - 1) % 16 + 1 FROM generate_series(1, 400) i;

-- Also add 128 cold-only groups whose members live exclusively in partitions 2..4 (spans multiple COW chunks).
INSERT INTO dim_entities SELECT i, 100 + ((i - 101) % 128) + 1 FROM generate_series(101, 400) i;

CREATE TABLE facts (entity_id int, event_date date, cat text, score int, active bool);
CREATE INDEX facts_base ON facts USING sift_col (entity_id, event_date, cat, score, active)
	WITH (key_order = 'entity_id, event_date', track_changes = 'ctid');
SELECT sift._test_f2_split_many('facts_base', 1, NULL, 3, 100) = 3 AS split_four;

INSERT INTO facts
SELECT 1 + (i * 17) % 400, date '2025-01-01' + i % 90, 'c' || (i % 12), i % 37, (i % 9) <> 0
FROM generate_series(1, 8192) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) AS init_flushed
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \gset
ANALYZE facts, dim_entities;

SELECT 'partitions', count(*) = 4 FROM sift._test_f2_partitions('facts_base');

SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, event_date)
	WITH (base = 'facts_base', pairs = 'dim_entities(entity_id, group_id)',
		dims = 'cat', measures = 'score', refresh = 'manual')
	WHERE active;
SELECT granules AS full_granules, row_decodes AS full_decodes
FROM sift._test_f2_scope_build_stats(true) \gset

SELECT $$SELECT cat, count(*), sum(score), min(score), max(score) FROM facts
WHERE active AND entity_id IN (SELECT entity_id FROM dim_entities WHERE group_id = 1)
GROUP BY cat$$ AS q_hot,
$$SELECT date_trunc('month', event_date) AS m, count(*), sum(score) FROM facts
WHERE active AND entity_id IN (SELECT entity_id FROM dim_entities WHERE group_id = 1)
GROUP BY 1$$ AS q_month,
$$SELECT cat, count(*), sum(score), min(score), max(score) FROM facts
WHERE active AND entity_id IN (SELECT entity_id FROM dim_entities WHERE group_id = 101)
GROUP BY cat$$ AS q_cold,
$$SELECT group_id, count(*), sum(score), min(score), max(score) FROM facts
JOIN dim_entities USING (entity_id) WHERE active GROUP BY group_id$$ AS q_all \gset

SELECT 'baseline',
	pg_temp.derived_same(:'q_hot'),
	pg_temp.derived_same(:'q_month'),
	pg_temp.derived_same(:'q_cold'),
	pg_temp.derived_same(:'q_all'),
	pg_temp.derived_uses(pg_temp.derived_plan(:'q_hot'), 'facts_scope');

-- Heavy churn + compaction (replacing all parts) in partition 1 only (entity_id < 100).
DELETE FROM facts WHERE entity_id < 100 AND score < 10;
INSERT INTO facts
SELECT 1 + (i * 7) % 99, date '2025-01-01' + i % 90, 'c' || (i % 14), (i % 50) + 100, true
FROM generate_series(1, 1024) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) AS flushed
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \gset
WITH gens AS (
	SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL)
)
SELECT 'compacted_p1', done FROM gens, sift._test_f2_compact('facts_base', 1, NULL, gens.ids);

-- Measure granules decoded on refresh of 1 hot partition out of 4.
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT reused_hot_hits FROM sift._test_f2_scope_pack_stats(true) \gset
SELECT * FROM sift.maintain('facts_scope') \gset
SELECT 'part_local_refresh',
	s.full = 0 AS no_full_rebuild,
	s.parts = 1 AS parts_refresh,
	s.granules * 2 < :full_granules AS only_hot_part_granules,
	pg_temp.derived_same(:'q_hot') AS hot_ok,
	pg_temp.derived_same(:'q_month') AS month_ok,
	pg_temp.derived_same(:'q_cold') AS cold_ok,
	pg_temp.derived_same(:'q_all') AS all_ok,
	pg_temp.derived_clean('facts_scope') AS clean
FROM sift._test_f2_scope_build_stats(false) s;

SELECT 'cow_cold_reuse', reused_chunks > 0 OR extent_reuses > 0
FROM sift._test_f2_scope_pack_stats(false);

SELECT 'part_local_visits', count(*) = 32,
	bool_and(backend_visits > 0) FILTER (WHERE resource_id IN (
		'plan_drops_part_local.visits', 'pcontrib_load_cold.visits', 'refresh_kept_load.visits',
		'refresh_all_parts_dirty.visits', 'prepare_part_swap.visits',
		'diff_partition_parts.visits', 'f2s_diff_parts.visits',
		'seed_old_dict.visits', 'write_owners.visits'))
FROM sift._test_phases()
WHERE phase_id = 'scope.refresh.part_local' AND unit = 'count' AND resource_id IN (
	'plan_drops_part_local.visits', 'add_part_owned.visits',
	'repair_outputs_keep.visits', 'bytes_dup.visits', 'refresh_kept_load.visits',
	'fold_months_blob.visits', 'pcontrib_init_kept.visits',
	'pcw_merge_group.visits', 'pcw_push_entry.visits',
	'pcontrib_encode.visits', 'pcontrib_encode_l2.visits',
	'pcontrib_fold_blob.visits', 'pcontrib_key_range.visits',
	'pcontrib_load_cold.visits', 'pcontrib_merge_sources.visits',
	'pcw_copy_key_filtered.visits', 'pcw_finish.visits', 'pcw_init_budget.visits',
	'refresh_all_parts_dirty.visits', 'sbld_pcontrib_fold_key.visits',
	'sbld_pcontrib_prepare.visits', 'granule_part_id.visits',
	'part_id_in.visits', 'u64_in_sorted.visits',
	'u64_sort_dedup.visits', 'prepare_part_swap.visits',
	'refresh_dirty.visits', 'merge_scope.visits',
	'write_owners.visits', 'seed_old_dict.visits',
	'diff_partition_parts.visits', 'f2s_diff_parts.visits');

DROP TABLE facts, dim_entities;
DROP SCHEMA scope_part_refresh;
DROP EXTENSION pg_sift_test, pg_sift;
