-- VACUUM of a Format 2 sift_table with 500 internal partitions must not re-run
-- full-directory tail rehome or FSM list repacking on every relocate window.
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET maintenance_work_mem = '1MB';
SET work_mem = '1MB';

CREATE FUNCTION tail_work() RETURNS int8[] LANGUAGE sql AS $$
	SELECT ARRAY[
		coalesce(max(backend_visits) FILTER (WHERE phase_id = 'col.tail.rehome' AND resource_id = 'rehome_run.visits'), 0),
		coalesce(max(backend_visits) FILTER (WHERE phase_id = 'col.tail.rehome' AND resource_id = 'admit_list.visits'), 0),
		coalesce(max(backend_visits) FILTER (WHERE phase_id = 'core.fsm.reclaim' AND resource_id = 'repack_lists.visits'), 0)
	] FROM sift._test_phases() $$;

CREATE TABLE fvp (k int, id bigint, pad text, PRIMARY KEY (k, id)) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift._test_f2_split_many('fvp', 1, NULL, 500, 1);
INSERT INTO fvp SELECT 1 + g / 50, g, repeat('x', 40) || g FROM generate_series(1, 25000) g;
VACUUM FREEZE fvp;
INSERT INTO fvp SELECT 1 + g / 50, 25000 + g, repeat('y', 40) || g FROM generate_series(1, 25000) g;
DELETE FROM fvp WHERE id % 30 = 0;
SET sift.backend_cache_kb = '1MB';

CREATE TEMP TABLE work_before AS SELECT tail_work() AS w;
VACUUM fvp;
CREATE TEMP TABLE work_after AS SELECT tail_work() AS w;

SELECT
	(a.w[1] - b.w[1]) <= 8 AS bounded_rehome_runs,
	(a.w[2] - b.w[2]) <= 4000 AS bounded_admit_lists,
	(a.w[3] - b.w[3]) <= 200 AS bounded_repack_lists
FROM work_before b, work_after a;

SELECT count(*) AS live_rows FROM fvp;
SELECT count(*) AS check_issues FROM sift.check('fvp'::regclass, false);

DROP FUNCTION tail_work();
DROP TABLE fvp;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
