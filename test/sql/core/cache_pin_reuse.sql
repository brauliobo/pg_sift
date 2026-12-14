\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE pin_rows AS SELECT i, i % 17 AS k, 'value' || i % 13 AS label FROM generate_series(1,4096) i;
CREATE TEMP TABLE pin_expected AS SELECT k, label, count(*) AS n FROM pin_rows GROUP BY k, label;
CREATE INDEX pin_col ON pin_rows USING sift_col (k, label, i);
VACUUM ANALYZE pin_rows;
SELECT sift._test_cache_stress(true);
SET enable_seqscan = off;
PREPARE pin_check AS WITH actual AS (SELECT k, label, count(*) AS n FROM pin_rows GROUP BY k, label)
SELECT count(*) AS differences FROM ((TABLE actual EXCEPT ALL TABLE pin_expected)
UNION ALL (TABLE pin_expected EXCEPT ALL TABLE actual)) d;
EXECUTE pin_check;
DISCARD PLANS;
EXECUTE pin_check;
DEALLOCATE pin_check;
SELECT sift._test_cache_stress(false);
SELECT count(*) = 14 AND bool_or(resource_id = 'container_lookup.visits' AND backend_visits > 0) AS tracked
FROM sift._test_phases()
WHERE phase_id = 'core.cache.eviction' AND unit = 'count' AND resource_id IN (
	'col_delta_part_map_ref.visits', 'col_delta_part_map_unref.visits', 'container_lookup.visits',
	'container_reserve.visits', 'find_any_tracked_entry.visits', 'fingerprint.visits',
	'keep_rows.visits', 'leaf_evict_all.visits', 'mark_children.visits',
	'opened_for.visits', 'plan_scope_map_get.visits', 'plan_scope_map_put.visits',
	'registry_add.visits', 'resolve_pending_resets_slow.visits');
DROP TABLE pin_rows, pin_expected;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
