\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE TABLE dim_pairs (member int, owner_id int, PRIMARY KEY (member, owner_id));
INSERT INTO dim_pairs VALUES (0,1),(1,1),(2,2),(3,2);
CREATE TABLE facts (id int PRIMARY KEY, day date, member int, category int, amount int, excluded_at timestamp);
CREATE INDEX facts_base ON facts USING sift_col (id, day, member, category, amount, excluded_at)
	WITH (key_order = 'id', time_slice = '1 month', track_changes = 'ctid', preagg = 'off');
SELECT sift._test_f2_split('facts_base', 1, NULL, 513) > 1;
INSERT INTO facts SELECT i, CASE WHEN i <= 512 THEN date '2025-01-01' ELSE date '2025-03-01' END,
	i % 4, i % 3, i, NULL FROM generate_series(1,1024) i;
SELECT bool_and(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) FROM sift._test_f2_partitions('facts_base') WHERE has_slab;
ANALYZE facts;
ANALYZE dim_pairs;
CREATE INDEX facts_scope ON facts USING sift_scope (member, day)
	WITH (pairs = 'dim_pairs(member, owner_id)', dims = 'category', measures = 'amount') WHERE excluded_at IS NULL;
SELECT 'parts', count(*) = 2, min(key_lo) = 513, bool_and(nparts > 0 AND NOT has_slab)
FROM sift._test_f2_partitions('facts_base');
SELECT $$SELECT category, count(*), sum(amount) FROM facts WHERE excluded_at IS NULL AND
	member IN (SELECT member FROM dim_pairs WHERE owner_id = 1)
	AND day >= date '2025-03-01' AND day < date '2025-04-01' GROUP BY category$$ AS q \gset
SELECT replace(replace(:'q','03-01','01-01'),'04-01','02-01') AS hist \gset
UPDATE facts SET amount = -10, category = 2 WHERE id = 513;
SELECT 'delta', sum(bytes) > 0 FROM sift.index_size_breakdown('facts_base') WHERE category = 'col_delta';
CREATE FUNCTION pg_temp.check_scope(label text, q text) RETURNS TABLE (
	step text, parity bool, source text, coverage text, partitions int, pages bool, corrected int, tracked bool, reason text
) LANGUAGE plpgsql AS $$
DECLARE plan jsonb := pg_temp.derived_plan(q, true, true);
BEGIN
	RETURN QUERY SELECT label, pg_temp.derived_same(q), plan->>'Scope Source', plan->>'Summary Coverage',
		(plan->>'Column Delta Partitions Read')::int, (plan->>'Column Delta Pages Read')::int > 0,
		(plan->>'Column Delta Rows Corrected')::int, (plan->>'Overlay Peak Bytes')::bigint > 0, plan->>'Scope Fallback';
END $$;
SELECT * FROM pg_temp.check_scope('historical', :'hist');
SELECT * FROM pg_temp.check_scope('recent', :'q');
SELECT * FROM pg_temp.check_scope('warm', :'q');
SELECT replace(replace(:'q', 'category, ', ''), ' GROUP BY category', '') AS flat \gset
SELECT * FROM pg_temp.check_scope('flat', :'flat');
UPDATE facts SET amount = NULL, category = 1 WHERE id = 513;
SELECT * FROM pg_temp.check_scope('null', :'q');
UPDATE facts SET amount = 2000 WHERE id = 513;
UPDATE facts SET excluded_at = timestamp '2025-03-05' WHERE id = 516;
SELECT * FROM pg_temp.check_scope('excluded', :'q');
UPDATE facts SET excluded_at = NULL WHERE id = 516;
SELECT * FROM pg_temp.check_scope('included', :'q');
BEGIN;
UPDATE facts SET amount = 0 WHERE id = 517;
ROLLBACK;
SELECT * FROM pg_temp.check_scope('rollback', :'q');
UPDATE facts SET amount = 10000 WHERE id = 1024;
SELECT replace(:'q', 'sum(amount)', 'min(amount), max(amount)') AS extrema \gset
SELECT * FROM pg_temp.check_scope('extrema', :'extrema');
DELETE FROM facts WHERE id = 513;
SELECT * FROM pg_temp.check_scope('deleted', :'q');
INSERT INTO facts VALUES (1025, date '2025-03-01', 1, 0, 200, NULL);
UPDATE facts SET amount = 300 WHERE id = 1025;
SELECT * FROM pg_temp.check_scope('inserted', :'q');
UPDATE facts SET day = date '2025-01-15' WHERE id = 520;
SELECT * FROM pg_temp.check_scope('moved in', :'hist');
SELECT * FROM pg_temp.check_scope('moved out', :'q');
UPDATE facts SET member = 1 WHERE id = 519;
SELECT * FROM pg_temp.check_scope('member', :'q');
UPDATE facts SET amount = 800 WHERE id = 514;
UPDATE dim_pairs SET owner_id = 1 WHERE member = 2;
SELECT * FROM pg_temp.check_scope('pair added', :'q');
UPDATE dim_pairs SET owner_id = 2 WHERE member = 0;
SELECT * FROM pg_temp.check_scope('pair removed', :'q');
SELECT 'visits', count(*) = 13 AND bool_and(backend_visits > 0) FROM sift._test_phases()
WHERE phase_id = 'scope.read.overlay' AND unit = 'count' AND resource_id IN (
    'patch_next.visits',
	'decode_sel.visits', 'f2s_project_want.visits', 'load_partitions.visits', 'f2s_added_rows.visits',
	'f2s_parts_rows.visits', 'part_runs_rows.visits',
	'granule_excl_mode.visits', 'map_peak.visits', 'selected_rows.visits', 'replace_rows.visits',
	'replace_part.visits', 'f2s_replacements.visits');
UPDATE facts SET amount = -id WHERE id BETWEEN 521 AND 578;
SELECT * FROM pg_temp.check_scope('at limit', :'q');
SET work_mem = '64kB';
SELECT * FROM pg_temp.check_scope('memory', :'q');
RESET work_mem;
UPDATE facts SET amount = -id WHERE id = 579;
SELECT * FROM pg_temp.check_scope('cap', :'q');
DROP INDEX facts_scope;
CREATE INDEX facts_scope ON facts USING sift_scope (member, day)
	WITH (pairs = 'dim_pairs(member, owner_id)', dims = 'category', measures = 'amount', ring_cols = '') WHERE excluded_at IS NULL;
UPDATE facts SET amount = amount + 7 WHERE id IN (2, 300);
SELECT 'absorbed', status FROM sift.maintain('facts_scope');
SELECT * FROM pg_temp.check_scope('absorbed', :'hist');
UPDATE facts SET amount = amount + 7 WHERE id = 3;
SELECT * FROM pg_temp.check_scope('past absorbed', :'hist');
SELECT 'counted', count(*) = 6 AND bool_and(backend_visits > 0) FROM sift._test_phases()
WHERE phase_id = 'scope.read.overlay' AND unit = 'count' AND resource_id IN ('read_deltas.visits', 'delta_lower.visits',
	'check_part.visits', 'scope_absorbed_cells.visits', 'f2s_patch_counted.visits', 'f2s_gran_counted.visits');
DROP TABLE facts, dim_pairs;
DROP EXTENSION pg_sift_test, pg_sift;
