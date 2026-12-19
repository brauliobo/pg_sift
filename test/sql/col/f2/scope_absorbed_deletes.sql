\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
CREATE TABLE links (m int NOT NULL, k int NOT NULL, active bool NOT NULL);
CREATE UNIQUE INDEX direct ON links (m, k) WHERE active;
INSERT INTO links SELECT m, (m - 1) / 1024, true FROM generate_series(1, 4096) m;
CREATE TABLE facts AS SELECT i id, i m, date '2025-01-01' + i % 31 AS day, i % 5 kind, i % 17 x, i % 19 y FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) links;
VACUUM (FREEZE, ANALYZE) facts;
SET sift.test_limits = 'f2_granule_rows=128,rowbuf_rows=1024';
CREATE INDEX facts_base ON facts USING sift_col (id, m, day, kind, x, y)
	WITH (key_order = 'm,day', preagg = 'off', track_changes = 'ctid');
SET sift.test_limits = 'f2_granule_rows=128';
CREATE INDEX facts_rollup ON facts USING sift_scope (m, day)
	WITH (pairs = 'links(m,k) using direct', dims = 'kind', measures = 'x,y', refresh = 'manual');
CREATE FUNCTION pg_temp.totals(agg bool) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE r jsonb;
BEGIN
	PERFORM set_config('sift.agg_force', agg::text, true);
	PERFORM set_config('sift.enable_agg', agg::text, true);
	SELECT jsonb_agg(t ORDER BY t.k, t.kind) INTO r FROM (SELECT l.k, f.kind, count(*) n, sum(f.x) sx, min(f.y) mn, max(f.y) mx
		FROM facts f JOIN links l ON l.m = f.m AND l.active GROUP BY 1, 2) t;
	RETURN r;
END $$;
CREATE FUNCTION pg_temp.matches() RETURNS bool LANGUAGE sql AS $$
	SELECT pg_temp.totals(true) = pg_temp.totals(false) AND NOT EXISTS (SELECT FROM sift.check('facts_rollup', true))
$$;
DELETE FROM facts WHERE id IN (1, 1500, 4000);
VACUUM facts;
SELECT 'handoff', status FROM sift.maintain('facts_rollup');
SELECT 'deleted', pg_temp.matches();
SELECT * FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT 'absorb', status FROM sift.maintain('facts_rollup');
SELECT 'absorbed', pg_temp.matches(), full_builds = 0 FROM sift._test_f2_scope_refresh_stats(false);
SELECT 'merged', sift.merge('facts_base', true) IS NOT NULL;
SELECT 'merged', pg_temp.matches();
SELECT * FROM sift._test_f2_scope_build_stats(true) \g /dev/null
SELECT 'handed', status FROM sift.maintain('facts_rollup');
SELECT 'handed', pg_temp.matches(), granules = 0 FROM sift._test_f2_scope_build_stats(false);
UPDATE facts SET x = x + 100 WHERE id IN (10, 20);
SELECT 'updated', status FROM sift.maintain('facts_rollup');
SELECT 'updated', pg_temp.matches();
UPDATE facts SET x = x + 100 WHERE id IN (10, 30);
SELECT 'moved', status FROM sift.maintain('facts_rollup');
SELECT 'moved', pg_temp.matches();
SELECT 'visited', count(*) = 45, bool_and(backend_visits > 0) FROM sift._test_phases()
WHERE phase_id = 'scope.refresh.absorb' AND unit = 'count'
	AND resource_id IN ('add_hit.visits', 'delta_free.visits', 'delta_gone.visits', 'delta_part.visits',
		'f2s_absorb.visits', 'f2s_absorbed_verify.visits', 'f2s_diff_parts_with_mode.visits',
		'f2s_lineage_map_holds.visits', 'f2s_lineage_plan_remap.visits', 'find_absorbed_parts.visits',
		'fold_granule.visits', 'fresh_rows.visits', 'held_granules_hit.visits', 'maps_hold.visits',
		'note_edited.visits', 'note_owners.visits', 'noted_dirty.visits', 'scope_absorbed_add.visits',
		'scope_absorbed_keep.visits', 'scope_dirty_rows.visits', 'scope_free_taken.visits',
		'scope_held_granules.visits', 'scope_keep_l2.visits', 'scope_member_lower.visits', 'scope_slice_swaps.visits', 'scope_take_rows.visits',
		'swap_slice.visits', 'take_key.visits', 'take_node.visits', 'verify_part_rows.visits',
		'add_leaves.visits', 'countable_col.visits', 'f2s_absorb_deltas.visits', 'f2s_moved.visits', 'keep_moved.visits',
		'moved_rows.visits', 'plain_measure.visits', 'plan_deltas_unread.visits', 'psub_add_many.visits', 'read_part.visits',
		'set_cells.visits', 'slot_entry.visits', 'f2s_deltas_unread.visits', 'counted_bloom.visits', 'f2s_diff_deltas.visits');
DELETE FROM facts WHERE id = 2600;
VACUUM facts;
SET sift.test_absorb_live_row = on;
SELECT 'mutant', status FROM sift.maintain('facts_rollup');
RESET sift.test_absorb_live_row;
SELECT 'mutant', backend_visits > 0 FROM sift._test_phases()
WHERE phase_id = 'scope.refresh.absorb' AND unit = 'count' AND resource_id = 'with_live_row.visits';
SELECT 'mutant', count(*) = 1, bool_and(detail LIKE 'The scope summary leaves out row % which is not deleted.')
FROM sift.check('facts_rollup', true);
DROP TABLE facts, links;
DROP EXTENSION pg_sift_test, pg_sift;
