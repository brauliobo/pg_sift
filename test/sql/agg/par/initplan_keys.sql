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
	('SELECT o.g, (SELECT sum(counter_a) FROM facts WHERE id < (SELECT o.g * 30000)) FROM (VALUES (1), (2), (3)) o(g)'),
	('SELECT o.g, s.* FROM (VALUES (1), (2), (3)) o(g) LEFT JOIN (SELECT id, counter_a FROM facts WHERE id < (SELECT 50000) ORDER BY counter_a DESC, id LIMIT 3 OFFSET 0) s ON o.g > 0');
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
SELECT plan(q) ~ 'Parallel Custom Scan \(Sift (Aggregate|Ordered Scan)\)' AS parallel, plan(q) ~ 'Gather( Merge)? \(actual rows=[13](\.00)? loops=3\)' AS rescanned, answer(q) AS got,
	answer(q) = a AS same
FROM want ORDER BY q;

-- A value only the leader computes (a PARALLEL RESTRICTED function) in a FILTER, a scan key, an OR the scan tests, a key of a jsonb document or the array that prunes the partitions keeps
-- the scan in the leader; the same query with a constant runs in the workers. Every answer is the heap's.
CREATE FUNCTION leader_int(v int) RETURNS int LANGUAGE plpgsql STABLE PARALLEL RESTRICTED AS $$ BEGIN RETURN v; END $$;
CREATE FUNCTION leader_ints(v int[]) RETURNS int[] LANGUAGE plpgsql STABLE PARALLEL RESTRICTED AS $$ BEGIN RETURN v; END $$;
CREATE TABLE docs (id int NOT NULL, doc jsonb NOT NULL) WITH (autovacuum_enabled = false);
-- 13 granules of 8192 rows, as facts: the parallel scan has units to share
INSERT INTO docs SELECT i, jsonb_build_object('k', i % 7) FROM generate_series(1, 106496) i;
CREATE INDEX docs_col ON docs USING sift_col (id, doc) WITH (paths = 'doc.k int4');
CREATE TABLE parts (p int NOT NULL, id int NOT NULL, counter_a int NOT NULL) PARTITION BY LIST (p);
CREATE TABLE parts_1 PARTITION OF parts FOR VALUES IN (1) WITH (autovacuum_enabled = false);
CREATE TABLE parts_2 PARTITION OF parts FOR VALUES IN (2) WITH (autovacuum_enabled = false);
CREATE TABLE parts_3 PARTITION OF parts FOR VALUES IN (3) WITH (autovacuum_enabled = false);
-- 13 granules of 8192 rows over three partitions: the parallel scan has units to share in each
INSERT INTO parts SELECT 1 + i % 3, i, i % 1000 FROM generate_series(1, 106496) i;
CREATE INDEX parts_col ON parts USING sift_col (p, id, counter_a);
VACUUM (FREEZE, ANALYZE) docs, parts;
TRUNCATE queries;
INSERT INTO queries VALUES
	('SELECT count(*) FILTER (WHERE counter_a < leader_int(500)), sum(counter_a) FROM facts WHERE id < 50000'),
	('SELECT count(*) FILTER (WHERE counter_a < 500), sum(counter_a) FROM facts WHERE id < 50000'),
	('SELECT count(*), sum(counter_a) FROM facts WHERE id < leader_int(50000)'),
	('SELECT count(*), sum(counter_a) FROM facts WHERE counter_a < leader_int(500) OR id < 10'),
	('SELECT count(*), sum(counter_a) FROM facts WHERE counter_a < 500 OR id < 10'),
	('SELECT count(*), sum(id) FROM docs WHERE (doc->>''k'')::int4 = leader_int(3)'),
	('SELECT count(*), sum(id) FROM docs WHERE (doc->>''k'')::int4 = 3'),
	('SELECT count(*), sum(counter_a) FROM parts WHERE p = ANY (leader_ints(ARRAY[1, 3]))'),
	('SELECT count(*), sum(counter_a) FROM parts WHERE p = ANY (ARRAY[1, 3])');
SET sift.enable_agg = off;
DROP TABLE want;
CREATE TEMP TABLE want AS SELECT q, answer(q) AS a FROM queries;
RESET sift.enable_agg;
SELECT q ~ 'leader_' AS leader, plan(q) ~ 'Custom Scan \(Sift Aggregate\)' AS sift, plan(q) ~ 'Parallel Custom Scan' AS parallel, answer(q) = a AS same
FROM want ORDER BY q;

DROP FUNCTION answer(text), plan(text), leader_int(int), leader_ints(int[]);
DROP TABLE facts, docs, parts;
