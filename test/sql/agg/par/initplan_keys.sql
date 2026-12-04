-- A parallel Sift Aggregate whose scan key reads an InitPlan of its Gather: the InitPlan runs after the nodes began, so the leader binds the key when the Gather starts its
-- workers and each worker binds it once it received the value (a key bound at the start reads no value: id < 0 counted no row). The Gather on the inner side of a nested loop
-- is rescanned for each outer row. A key that reads the outer row widens on each rescan (30000, 60000, 90000): the planner leaves it to PostgreSQL (an InitPlan with an outer
-- reference is no key the scan starts with, agg/safety.c initplan_ok), and its answers stay the heap's. Every answer is the heap's.
SET client_min_messages = warning;
SET jit = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE facts (id int NOT NULL, counter_a int NOT NULL) WITH (autovacuum_enabled = false);
-- 13 granules of 8192 rows: the parallel scan has units to share
INSERT INTO facts SELECT i, i % 1000 FROM generate_series(1, 106496) i;
CREATE INDEX facts_col ON facts USING sift_col (id, counter_a);
VACUUM (FREEZE, ANALYZE) facts;

CREATE FUNCTION answer(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text; BEGIN
	EXECUTE 'SELECT string_agg(t::text, '';'' ORDER BY t::text) FROM (' || q || ') t' INTO r;
	RETURN r;
END $$;
CREATE FUNCTION plan(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; r text := ''; BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		r := r || l || E'\n';
	END LOOP;
	RETURN r;
END $$;
CREATE TEMP TABLE queries (q text);
INSERT INTO queries VALUES
	('SELECT count(*), sum(counter_a) FROM facts WHERE id < (SELECT 50000)'),
	('SELECT count(*), sum(counter_a) FROM facts WHERE id > (SELECT 50000)'),
	('SELECT o.g, s.* FROM (VALUES (1), (2), (3)) o(g) LEFT JOIN (SELECT count(*), sum(counter_a) FROM facts WHERE id < (SELECT 50000) OFFSET 0) s ON o.g > 0'),
	('SELECT o.g, (SELECT sum(counter_a) FROM facts WHERE id < (SELECT o.g * 30000)) FROM (VALUES (1), (2), (3)) o(g)');
SET sift.enable_agg = off;
CREATE TEMP TABLE want AS SELECT q, answer(q) AS a FROM queries;
RESET sift.enable_agg;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
SET enable_material = off;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SELECT plan(q) ~ 'Parallel Custom Scan \(Sift Aggregate\)' AS parallel, plan(q) ~ 'Gather \(actual rows=1(\.00)? loops=3\)' AS rescanned, answer(q) AS got, answer(q) = a AS same
FROM want ORDER BY q;

DROP FUNCTION answer(text), plan(text);
DROP TABLE facts;
