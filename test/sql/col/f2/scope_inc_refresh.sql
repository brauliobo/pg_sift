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
SET maintenance_work_mem = '32MB';
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=64';

-- Deterministic 4-partition facts / dim_pairs fixture:
-- members 1..320 split into 4 base partitions (~80 members each), 8 scope keys (2 per partition).
-- Scope key 8 (members 281..320 in partition 4) is the untouched control key for Cases D and E.
CREATE TABLE dim_pairs (
	member_id int NOT NULL,
	scope_key int NOT NULL,
	PRIMARY KEY (member_id, scope_key)
) WITH (autovacuum_enabled = false);

INSERT INTO dim_pairs
SELECT m, ((m - 1) / 40) + 1
FROM generate_series(1, 320) m;

CREATE TABLE facts (
	id int NOT NULL,
	member_id int NOT NULL,
	event_day date NOT NULL,
	kind int NOT NULL,
	metric int NOT NULL,
	active bool NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX facts_base ON facts
	USING sift_col (id, member_id, event_day, kind, metric, active)
	WITH (key_order = 'member_id, event_day', preagg = 'off', track_changes = 'ctid');

SELECT sift._test_f2_split_many('facts_base', 1, NULL, 3, 80) = 3 AS split_4_parts;

INSERT INTO facts
SELECT
	i,
	1 + ((i - 1) % 320),
	date '2025-01-01' + ((i * 7) % 90),
	i % 4,
	100 + ((i * 19) % 500),
	(i % 11) <> 0
FROM generate_series(1, 12800) i;

SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) AS flushed_init
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
-- Promote each of the 4 partitions' initial L1 part to L2 without merging the 4 partitions.
SELECT bool_and(c.done) AS promoted_l2
FROM sift._test_f2_partitions('facts_base') part
CROSS JOIN LATERAL (
	SELECT array_agg(p.part_gen ORDER BY p.part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', part.part_id, part.key_lo) p
) g
CROSS JOIN LATERAL sift._test_f2_compact('facts_base', part.part_id, part.key_lo, g.ids) c \g /dev/null
ANALYZE facts, dim_pairs;

SELECT count(*) = 4 AS four_partitions
FROM sift._test_f2_partitions('facts_base');

CREATE FUNCTION pg_temp.check_key(label text, k int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	q_agg text;
	q_top_day text;
	q_top_metric text;
	ok_agg bool;
	ok_day bool;
	ok_metric bool;
	uses_scope bool;
BEGIN
	q_agg := format(
		'SELECT kind, count(*), sum(metric), min(metric), max(metric) '
		'FROM facts WHERE active AND member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = %s) '
		'GROUP BY kind', k);
	q_top_day := format(
		'SELECT id, member_id, event_day, kind, metric '
		'FROM facts WHERE active AND member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = %s) '
		'ORDER BY event_day DESC, id DESC LIMIT 12', k);
	q_top_metric := format(
		'SELECT id, member_id, event_day, kind, metric '
		'FROM facts WHERE active AND member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = %s) '
		'ORDER BY metric DESC, id DESC LIMIT 12', k);
	ok_agg := pg_temp.derived_same(q_agg);
	ok_day := pg_temp.derived_same(q_top_day, true);
	ok_metric := pg_temp.derived_same(q_top_metric, true);
	uses_scope := pg_temp.derived_uses(pg_temp.derived_plan(q_agg), 'facts_scope');
	RETURN format('%s|k=%s|agg=%s|top_day=%s|top_metric=%s|scope=%s',
				  label, k, ok_agg, ok_day, ok_metric, uses_scope);
END $$;

-- Initial build telemetry check
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \gset
CREATE INDEX facts_scope ON facts USING sift_scope (member_id, event_day)
	WITH (base = 'facts_base', pairs = 'dim_pairs(member_id, scope_key)',
		  dims = 'kind', measures = 'metric', ring_cols = 'id, kind, metric',
		  topk = '12', refresh = 'manual')
	WHERE active;

SELECT 'init', full_builds = 1 AS full_ok, rebuild_reason,
	rebuilt_partitions = 4 AS four_rebuilt,
	jsonb_typeof(decoded_rows_by_partition) = 'object' AS has_part_map,
	(SELECT count(*) FROM jsonb_object_keys(decoded_rows_by_partition)) = 4 AS four_decoded_parts,
	NOT EXISTS (SELECT FROM sift.check('facts_scope', true)) AS check_clean
FROM sift._test_f2_scope_refresh_stats(true);

SELECT pg_temp.check_key('init', 1);
SELECT pg_temp.check_key('init', 8);

-- ============================================================================
-- Case A: Pure compaction on partition 1 (zero deletes/updates)
-- ============================================================================
-- Seed a small part in partition 1 before the existing key range, promote it to L2, settle facts_scope,
-- then compact partition 1's two L2 parts purely via _test_f2_compact_step (tier=2) so bridge lineage is recorded.
INSERT INTO facts
SELECT 20000 + i, 1, date '2024-12-01' + (i % 28), i % 4, 200 + (i % 100), true
FROM generate_series(1, 320) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) AS flushed_a
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
SELECT part_id AS p1_id FROM sift._test_f2_partitions('facts_base') ORDER BY part_id LIMIT 1 \gset
WITH g AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', :p1_id, NULL) WHERE level < 2
)
SELECT done FROM g, sift._test_f2_compact('facts_base', :p1_id, NULL, g.ids) \g /dev/null
WITH g AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', :p1_id, NULL) WHERE level < 2
)
SELECT done FROM g, sift._test_f2_compact('facts_base', :p1_id, NULL, g.ids) \g /dev/null

SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

WITH gens AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', :p1_id, NULL) WHERE level = 2
)
SELECT 'case_a_compact', sift._test_f2_scope_compact_bridged('facts_base', :p1_id, NULL, gens.ids) AS compacted_p1
FROM gens;

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \gset
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

SELECT 'case_a_stats',
	full_builds = 0 AS no_full,
	rebuild_reason = 'none' AS reason_none,
	lineage_events_replayed >= 1 AS lineage_replayed,
	metadata_swaps >= 1 AS swaps_counter,
	decoded_rows_by_partition = '{}'::jsonb AS decoded_map_ok,
	NOT EXISTS (SELECT FROM sift.check('facts_scope', true)) AS check_clean
FROM sift._test_f2_scope_refresh_stats(true);

SELECT pg_temp.check_key('case_a', 1);
SELECT pg_temp.check_key('case_a', 8);

-- ============================================================================
-- Case B: Folded deletes / updates / min-max / Top-K on partition 1
-- ============================================================================
-- Delete rows holding extreme min/max metric and newest event_day in scope_key 1,
-- update other rows' metric and kind, then compact partition 1.
DELETE FROM facts
WHERE member_id BETWEEN 1 AND 40
  AND (metric <= 115 OR metric >= 585 OR event_day >= date '2025-03-28');

UPDATE facts
SET metric = metric + 37, kind = (kind + 1) % 4
WHERE member_id BETWEEN 1 AND 20 AND id % 5 = 0;

SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) AS flushed_b
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null

WITH gens AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', :p1_id, NULL)
	WHERE level >= 1
)
SELECT 'case_b_compact', done
FROM gens, sift._test_f2_compact('facts_base', :p1_id, NULL, gens.ids);

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \gset
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

SELECT 'case_b_stats',
	full_builds = 0 AS no_full,
	rebuild_reason = 'none' AS reason_none,
	folded_rows_applied >= 0 AND rebuilt_partitions = 1
		AND decoded_rows_by_partition ? :'p1_id'
		AND (decoded_rows_by_partition - :'p1_id') = '{}'::jsonb AS partition_local,
	NOT EXISTS (SELECT FROM sift.check('facts_scope', true)) AS check_clean
FROM sift._test_f2_scope_refresh_stats(true);

SELECT pg_temp.check_key('case_b', 1);
SELECT pg_temp.check_key('case_b', 2);
SELECT pg_temp.check_key('case_b', 8);

-- ============================================================================
-- Case D: 2,049+ pair edits + journal overflow (control key 8 untouched)
-- ============================================================================
-- Apply 2,060 pair edits across scope keys 1..7 (crossing the 2,048 threshold)
-- while keeping control key 8 (members 281..320) completely untouched.
INSERT INTO dim_pairs
SELECT 10000 + i, 1 + (i % 7)
FROM generate_series(1, 2060) i;

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \gset
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

SELECT 'case_d_2060_edits',
	dirty_members = 2060 AND full_builds = 0 AS tracked_large_edit,
	NOT EXISTS (SELECT FROM sift.check('facts_scope', true)) AS check_clean
FROM sift._test_f2_scope_refresh_stats(true);

SELECT pg_temp.check_key('case_d_edits', 1);
SELECT pg_temp.check_key('case_d_control', 8);

-- Force journal overflow / lineage reset via TRUNCATE + re-seed (control key 8 unchanged in membership)
TRUNCATE dim_pairs;
INSERT INTO dim_pairs
SELECT m, ((m - 1) / 40) + 1
FROM generate_series(1, 320) m;

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \gset
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

SELECT 'case_d_overflow',
	full_builds = 0 AND rebuild_reason = 'none',
	rebuilt_partitions = 0 AND decoded_rows_by_partition = '{}'::jsonb,
	dirty_members = 2060 AND dirty_keys = 7,
	NOT EXISTS (SELECT FROM sift.check('facts_scope', true))
FROM sift._test_f2_scope_refresh_stats(true);

SELECT pg_temp.check_key('case_d_overflow', 1);
SELECT pg_temp.check_key('case_d_overflow_control', 8);

TRUNCATE dim_pairs;
INSERT INTO dim_pairs SELECT m, ((m - 1) / 40 + 1) % 8 + 1 FROM generate_series(1, 320) m;
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \gset
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null
SELECT 'case_d_all_changed',
	full_builds = 0 AND rebuild_reason = 'none' AS reconciled,
	dirty_members = 320 AS every_member,
	dirty_keys = 8 AS every_key,
	NOT EXISTS (SELECT FROM sift.check('facts_scope', true)) AS check_clean
FROM sift._test_f2_scope_refresh_stats(true);
SELECT pg_temp.check_key('case_d_all_changed', 1);
SELECT pg_temp.check_key('case_d_all_changed', 8);

TRUNCATE dim_pairs;
INSERT INTO dim_pairs SELECT m, ((m - 1) / 40) + 1 FROM generate_series(1, 320) m;
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

-- ============================================================================
-- Case E: Forced lineage loss on 1 partition (partition isolation verification)
-- ============================================================================
-- Identify partitions 1..4 by part_id and key_lo.
SELECT part_id AS p2_id, key_lo AS p2_lo FROM sift._test_f2_partitions('facts_base') ORDER BY part_id OFFSET 1 LIMIT 1 \gset
SELECT part_id AS p3_id FROM sift._test_f2_partitions('facts_base') ORDER BY part_id OFFSET 2 LIMIT 1 \gset
SELECT part_id AS p4_id FROM sift._test_f2_partitions('facts_base') ORDER BY part_id OFFSET 3 LIMIT 1 \gset

-- Seed small parts in partition 1 (members 1..40) and partition 2 (members 81..120), promote to L2, settle scope.
INSERT INTO facts
SELECT 30000 + i, 1 + (i % 40), date '2025-03-01' + (i % 20), i % 4, 300 + (i % 50), true
FROM generate_series(1, 200) i;
INSERT INTO facts
SELECT 35000 + i, 81 + (i % 40), date '2025-03-01' + (i % 20), i % 4, 310 + (i % 50), true
FROM generate_series(1, 200) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) AS flushed_e
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null

WITH g1 AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', :p1_id, NULL) WHERE level < 2
),
g2 AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', :p2_id, :p2_lo) WHERE level < 2
)
SELECT
	(SELECT done FROM sift._test_f2_compact('facts_base', :p1_id, NULL, g1.ids)),
	(SELECT done FROM sift._test_f2_compact('facts_base', :p2_id, :p2_lo, g2.ids))
FROM g1, g2 \g /dev/null
WITH g1 AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', :p1_id, NULL) WHERE level < 2
),
g2 AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', :p2_id, :p2_lo) WHERE level < 2
)
SELECT
	(SELECT done FROM sift._test_f2_compact('facts_base', :p1_id, NULL, g1.ids)),
	(SELECT done FROM sift._test_f2_compact('facts_base', :p2_id, :p2_lo, g2.ids))
FROM g1, g2 \g /dev/null

SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

-- Compact both partition 1 and partition 2 L2 parts with bridge lineage enabled, without merging the 4 partitions.
WITH g1 AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', :p1_id, NULL) WHERE level = 2
),
g2 AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', :p2_id, :p2_lo) WHERE level = 2
)
SELECT 'case_e_compact',
	sift._test_f2_scope_compact_bridged('facts_base', :p1_id, NULL, g1.ids) AS p1_done,
	sift._test_f2_scope_compact_bridged('facts_base', :p2_id, :p2_lo, g2.ids) AS p2_done
FROM g1, g2;

-- Force lineage loss on ONLY partition 1 (leaving partition 2's lineage intact and partitions 3 & 4 untouched).
SELECT 'case_e_drop_lineage',
	sift._test_f2_scope_drop_lineage('facts_base', :p1_id) >= 1 AS dropped_p1;

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \gset
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

SELECT 'case_e_stats',
	full_builds = 0 AND rebuilt_partitions BETWEEN 1 AND 2 AS bounded_rebuild,
	(decoded_rows_by_partition ? :'p1_id') AS decoded_p1,
	(decoded_rows_by_partition - :'p1_id' - :'p2_id') = '{}'::jsonb AS decoded_map_ok,
	NOT EXISTS (SELECT FROM sift.check('facts_scope', true)) AS check_clean
FROM sift._test_f2_scope_refresh_stats(true);

SELECT pg_temp.check_key('case_e_p1', 1);
SELECT pg_temp.check_key('case_e_p2', 3);
SELECT pg_temp.check_key('case_e_p3', 5);
SELECT pg_temp.check_key('case_e_p4', 8);

DROP TABLE facts, dim_pairs;
DROP EXTENSION pg_sift_test, pg_sift;
