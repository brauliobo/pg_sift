\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE SCHEMA f23_scope_native_v3;
SET search_path = f23_scope_native_v3, public;

-- ============================================================================
-- Case 1: 1 partition (single-partition keys keep direct L2, 0 unreachable bytes)
-- ============================================================================
CREATE TABLE dim_entities_1 (entity_id int, group_id int, PRIMARY KEY (entity_id, group_id));
INSERT INTO dim_entities_1 SELECT i, (i - 1) % 8 + 1 FROM generate_series(1, 160) i;

CREATE TABLE facts_1 (entity_id int, event_date date, cat text, score int, active bool);
CREATE INDEX facts_1_base ON facts_1 USING sift_col (entity_id, event_date, cat, score, active)
	WITH (key_order = 'entity_id, event_date', track_changes = 'ctid');
INSERT INTO facts_1
SELECT 1 + (i * 13) % 160, date '2025-01-01' + i % 60, 'c' || (i % 6), i % 31, (i % 7) <> 0
FROM generate_series(1, 1024) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_1_base', part_id, key_lo)) AS flushed
FROM sift._test_f2_partitions('facts_1_base') WHERE has_slab \gset
ANALYZE facts_1, dim_entities_1;

CREATE INDEX facts_1_scope ON facts_1 USING sift_scope (entity_id, event_date)
	WITH (base = 'facts_1_base', pairs = 'dim_entities_1(entity_id, group_id)',
		dims = 'cat', measures = 'score', refresh = 'manual')
	WHERE active;

SELECT $$SELECT group_id, cat, count(*), sum(score), min(score), max(score)
FROM facts_1 JOIN dim_entities_1 USING (entity_id) WHERE active GROUP BY group_id, cat$$ AS q1_all \gset

SELECT 'p1_init',
	version = 3 AS ver_ok,
	native_v3 AS is_v3,
	compat_native_v3 AS cap_ok,
	npartitions = 1 AS nparts_ok,
	unreachable_bytes = 0 AS zero_unreachable,
	part_cubes_bytes = 0 AS single_part_no_dup,
	pg_temp.derived_same(:'q1_all') AS parity_ok
FROM sift._test_f2_scope_v3_info('facts_1_scope', 0);

-- ============================================================================
-- Case 2: 4 partitions — zero unreachable bytes, bounded BPR (no duplicate global L2),
--         zero-remap compaction handoff, and 0 cold-partition fact decodes on churn
-- ============================================================================
CREATE TABLE dim_entities_4 (entity_id int, group_id int, PRIMARY KEY (entity_id, group_id));
INSERT INTO dim_entities_4 SELECT i, (i - 1) % 16 + 1 FROM generate_series(1, 400) i;
INSERT INTO dim_entities_4 SELECT i, 100 + ((i - 101) % 32) + 1 FROM generate_series(101, 400) i;

CREATE TABLE facts_4 (entity_id int, event_date date, cat text, score int, active bool);
CREATE INDEX facts_4_base ON facts_4 USING sift_col (entity_id, event_date, cat, score, active)
	WITH (key_order = 'entity_id, event_date', track_changes = 'ctid');
SELECT sift._test_f2_split_many('facts_4_base', 1, NULL, 3, 100) = 3 AS split_4 \gset

INSERT INTO facts_4
SELECT e, date '2025-01-01' + i % 120, 'c' || (i % 12), i % 37, (i % 9) <> 0
FROM generate_series(1, 4096) i, LATERAL (SELECT 1 + (i * 17) % 400 AS e) s
WHERE e NOT BETWEEN 81 AND 99;
SELECT bool_or(sift._test_f2_slab_flush('facts_4_base', part_id, key_lo)) AS flushed
FROM sift._test_f2_partitions('facts_4_base') WHERE has_slab \gset
ANALYZE facts_4, dim_entities_4;

CREATE INDEX facts_4_scope ON facts_4 USING sift_scope (entity_id, event_date)
	WITH (base = 'facts_4_base', pairs = 'dim_entities_4(entity_id, group_id)',
		dims = 'cat', measures = 'score', refresh = 'manual')
	WHERE active;

SELECT $$SELECT cat, count(*), sum(score), min(score), max(score) FROM facts_4
WHERE active AND entity_id IN (SELECT entity_id FROM dim_entities_4 WHERE group_id = 1)
GROUP BY cat$$ AS q4_hot,
$$SELECT date_trunc('month', event_date) AS m, count(*), sum(score) FROM facts_4
WHERE active AND entity_id IN (SELECT entity_id FROM dim_entities_4 WHERE group_id = 1)
GROUP BY 1$$ AS q4_month,
$$SELECT count(*), sum(score), min(score), max(score) FROM facts_4
WHERE active AND entity_id IN (SELECT entity_id FROM dim_entities_4 WHERE group_id = 1)
AND event_date BETWEEN date '2025-01-10' AND date '2025-02-20'$$ AS q4_day,
$$SELECT count(*), sum(score) FROM facts_4
WHERE NOT active AND entity_id IN (SELECT entity_id FROM dim_entities_4 WHERE group_id = 1)$$ AS q4_excl,
$$SELECT group_id, count(*), sum(score), min(score), max(score) FROM facts_4
JOIN dim_entities_4 USING (entity_id) WHERE active GROUP BY group_id$$ AS q4_all \gset

SELECT 'p4_init',
	version = 3 AS ver_ok,
	native_v3 AS is_v3,
	compat_native_v3 AS cap_ok,
	npartitions = 4 AS nparts_ok,
	unreachable_bytes = 0 AS zero_unreachable,
	part_local_keys >= 16 AS has_part_local_keys,
	part_cubes_bytes > 0 AND key_route_bytes > 0 AS has_v3_sections,
	l2_bytes < part_cubes_bytes AS no_dup_global_l2,
	pg_temp.derived_same(:'q4_hot') AS hot_ok,
	pg_temp.derived_same(:'q4_month') AS month_ok,
	pg_temp.derived_same(:'q4_day') AS day_ok,
	pg_temp.derived_same(:'q4_excl') AS excl_ok,
	pg_temp.derived_same(:'q4_all') AS all_ok,
	pg_temp.derived_uses(pg_temp.derived_plan(:'q4_hot'), 'facts_4_scope') AS uses_scope
FROM sift._test_f2_scope_v3_info('facts_4_scope', 0);

-- Pure bridged compaction on partition 1: zero-remap ScopeGenerationRunV3 update, 0 fact decodes
INSERT INTO facts_4
SELECT 81 + (i % 19), date '2025-01-01' + i % 90, 'c' || (i % 12), i % 29, true
FROM generate_series(1, 256) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_4_base', part_id, key_lo)) AS flushed
FROM sift._test_f2_partitions('facts_4_base') WHERE has_slab \gset
SELECT * FROM sift.maintain('facts_4_scope') \gset

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \gset
WITH gens AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids FROM sift._test_f2_parts('facts_4_base', 1, NULL)
)
SELECT 'p4_compact_bridged', sift._test_f2_scope_compact_bridged('facts_4_base', 1, NULL, gens.ids)
FROM gens;
SELECT * FROM sift.maintain('facts_4_scope') \gset
SELECT 'p4_handoff_v3',
	r.full_builds = 0 AS no_full,
	r.metadata_swaps = 1 AS swapped,
	r.decoded_rows_by_partition = '{}'::jsonb AS zero_decodes,
	v.unreachable_bytes = 0 AS zero_unreachable,
	pg_temp.derived_same(:'q4_hot') AS hot_ok,
	pg_temp.derived_same(:'q4_month') AS month_ok,
	pg_temp.derived_same(:'q4_all') AS all_ok
FROM sift._test_f2_scope_refresh_stats(true) r,
	 sift._test_f2_scope_v3_info('facts_4_scope', 0) v;

-- Churn + compaction on partition 1 only: 0 cold-partition fact decodes, 0 unreachable bytes
DELETE FROM facts_4 WHERE entity_id < 100 AND score < 10;
INSERT INTO facts_4
SELECT 1 + (i * 11) % 99, date '2025-01-01' + i % 120, 'c' || (i % 14), (i % 50) + 100, (i % 5) <> 0
FROM generate_series(1, 512) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_4_base', part_id, key_lo)) AS flushed
FROM sift._test_f2_partitions('facts_4_base') WHERE has_slab \gset
WITH gens AS (
	SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_4_base', 1, NULL)
)
SELECT 'p4_compact_churn', done FROM gens, sift._test_f2_compact('facts_4_base', 1, NULL, gens.ids);

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \gset
SELECT * FROM sift.maintain('facts_4_scope') \gset
SELECT 'p4_churn_refresh',
	r.full_builds = 0 AS no_full,
	r.rebuilt_partitions = 1 AS one_part,
	(SELECT bool_and(k = '1') FROM jsonb_object_keys(r.decoded_rows_by_partition) k) AS only_p1_decoded,
	v.unreachable_bytes = 0 AS zero_unreachable,
	v.l2_bytes < v.part_cubes_bytes AS no_dup_global_l2,
	pg_temp.derived_same(:'q4_hot') AS hot_ok,
	pg_temp.derived_same(:'q4_month') AS month_ok,
	pg_temp.derived_same(:'q4_day') AS day_ok,
	pg_temp.derived_same(:'q4_excl') AS excl_ok,
	pg_temp.derived_same(:'q4_all') AS all_ok,
	pg_temp.derived_clean('facts_4_scope') AS clean
FROM sift._test_f2_scope_refresh_stats(true) r,
	 sift._test_f2_scope_v3_info('facts_4_scope', 0) v;

-- ============================================================================
-- Case 3: 16 partitions — 0 cold-partition fact decodes across 15 cold partitions,
--         0 unreachable bytes, bounded BPR, exact EXCEPT ALL parity
-- ============================================================================
CREATE TABLE dim_entities_16 (entity_id int, group_id int, PRIMARY KEY (entity_id, group_id));
INSERT INTO dim_entities_16 SELECT i, (i - 1) % 8 + 1 FROM generate_series(1, 1600) i;

CREATE TABLE facts_16 (entity_id int, event_date date, cat text, score int, active bool);
CREATE INDEX facts_16_base ON facts_16 USING sift_col (entity_id, event_date, cat, score, active)
	WITH (key_order = 'entity_id, event_date', track_changes = 'ctid');
SELECT sift._test_f2_split_many('facts_16_base', 1, NULL, 15, 100) = 15 AS split_16 \gset

INSERT INTO facts_16
SELECT 1 + (i * 19) % 1600, date '2025-01-01' + i % 90, 'c' || (i % 10), i % 41, (i % 11) <> 0
FROM generate_series(1, 6144) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_16_base', part_id, key_lo)) AS flushed
FROM sift._test_f2_partitions('facts_16_base') WHERE has_slab \gset
ANALYZE facts_16, dim_entities_16;

CREATE INDEX facts_16_scope ON facts_16 USING sift_scope (entity_id, event_date)
	WITH (base = 'facts_16_base', pairs = 'dim_entities_16(entity_id, group_id)',
		dims = 'cat', measures = 'score', refresh = 'manual')
	WHERE active;

SELECT $$SELECT group_id, cat, count(*), sum(score), min(score), max(score) FROM facts_16
JOIN dim_entities_16 USING (entity_id) WHERE active GROUP BY group_id, cat$$ AS q16_all,
$$SELECT date_trunc('month', event_date) AS m, count(*), sum(score) FROM facts_16
WHERE active AND entity_id IN (SELECT entity_id FROM dim_entities_16 WHERE group_id = 1)
GROUP BY 1$$ AS q16_month \gset

DELETE FROM facts_16 WHERE entity_id < 100 AND score < 15;
INSERT INTO facts_16
SELECT 1 + (i * 7) % 99, date '2025-01-01' + i % 90, 'c' || (i % 10), (i % 40) + 50, true
FROM generate_series(1, 256) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_16_base', part_id, key_lo)) AS flushed
FROM sift._test_f2_partitions('facts_16_base') WHERE has_slab \gset
WITH gens AS (
	SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_16_base', 1, NULL)
)
SELECT 'p16_compact_p1', done FROM gens, sift._test_f2_compact('facts_16_base', 1, NULL, gens.ids);

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \gset
SELECT * FROM sift.maintain('facts_16_scope') \gset
SELECT 'p16_churn_refresh',
	r.full_builds = 0 AS no_full,
	r.rebuilt_partitions = 1 AS one_part,
	(SELECT bool_and(k = '1') FROM jsonb_object_keys(r.decoded_rows_by_partition) k) AS only_p1_decoded,
	v.npartitions = 16 AS nparts_16,
	v.unreachable_bytes = 0 AS zero_unreachable,
	v.l2_bytes < v.part_cubes_bytes AS no_dup_global_l2,
	pg_relation_size('facts_16_scope')::numeric / 6400 < 64 AS bounded_bpr,
	pg_temp.derived_same(:'q16_all') AS all_ok,
	pg_temp.derived_same(:'q16_month') AS month_ok,
	pg_temp.derived_clean('facts_16_scope') AS clean
FROM sift._test_f2_scope_refresh_stats(true) r,
	 sift._test_f2_scope_v3_info('facts_16_scope', 0) v;

-- Verify native v3 bounds visit registration
SELECT 'native_v3_visits', count(*) = 35,
	bool_and(backend_visits > 0) FILTER (WHERE resource_id IN (
		'build_part_dir.visits', 'emit_part_cubes.visits',
		'key_cube_merge.visits', 'meta_open.visits', 'resolve_local.visits',
		'plan_handoff_v3.visits', 'unreachable_bytes.visits'))
FROM sift._test_phases()
WHERE phase_id = 'scope.native.v3' AND unit = 'count' AND resource_id IN (
	'join_key_stream.visits', 'bloom_popcount.visits', 'excl_ensure.visits', 'join_merge_l2.visits',
	'excl_merge_key.visits', 'build_part_dir.visits', 'copy_parts.visits',
	'emit_part_cubes.visits', 'emit_part_dir.visits', 'gidx_part.visits',
	'granule_part_id.visits', 'meta_open.visits', 'part_dir_find.visits',
	'part_owner_at.visits', 'resolve_local.visits', 'route_key_range.visits',
	'unreachable_bytes.visits', 'collect_append.visits', 'crc32c_update.visits',
	'find_run_in_part.visits', 'excl_cube.visits', 'excl_months.visits',
	'excl_year_cube.visits', 'key_cube_merge.visits', 'blob_month_cube.visits',
	'days_scan.visits', 'foreach_key_blob.visits', 'retire_parts.visits',
	'handoff_produced.visits', 'plan_handoff_map.visits', 'plan_handoff_v3.visits',
	'coalesce_runs.visits', 'add_v3_slots.visits', 'refresh_manifest_part.visits',
	'refresh_parts.visits');

DROP TABLE facts_1, dim_entities_1, facts_4, dim_entities_4, facts_16, dim_entities_16;
DROP SCHEMA f23_scope_native_v3;
DROP EXTENSION pg_sift_test, pg_sift;
