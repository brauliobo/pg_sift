-- The parallel path of Sift Aggregate (src/agg/par/path.c) prices the granules the scan reads after pruning: a qual on a text column that is no key prunes no granule but leaves the pruning of
-- the other quals, so a scan of one entity stays in one process; a Var of a qual is matched to a key by its table attribute, whatever the order of the columns of the index. A LATERAL
-- generate_series of the fact row runs in the participants; ROLLUP and GROUPING SETS with a count(DISTINCT) run under a Gather too, routing the () set by set_idx. The compute threads of the
-- backend size their tables by PostgreSQL's memory of a hash aggregate (work_mem * hash_mem_multiplier). Every answer is compared with the plan without the node and the plan without workers.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers = 8;
SET max_parallel_workers_per_gather = 2;

-- the columns of the index are in another order than those of the table
CREATE TABLE pg_facts (note text, v float8, d date, eid int, tag text) WITH (autovacuum_enabled = false);
-- why: with PostgreSQL's own parallel costs a Gather pays for itself only over a scan of about two million rows (row 4 below)
INSERT INTO pg_facts SELECT 'n' || (i % 1000), (i % 97) * 0.5, date '2024-01-01' + (i % 365), i / 1000, 't' || (i % 13) FROM generate_series(1, 2000000) i;
CREATE INDEX pg_facts_col ON pg_facts USING sift_col (eid, tag, d, v, note);
VACUUM (FREEZE, ANALYZE) pg_facts;

-- (the SET clauses keep the settings of a call to the call)
CREATE FUNCTION pg_rows(q text, node bool, workers int) RETURNS text LANGUAGE plpgsql
SET sift.enable_agg FROM CURRENT SET max_parallel_workers_per_gather FROM CURRENT AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', node::text, true);
	PERFORM set_config('max_parallel_workers_per_gather', workers::text, true);
	EXECUTE format('SELECT md5(coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''')) FROM (%s) t', q) INTO r;
	RETURN r;
END $$;

-- the plan is the node's, under a Gather or not, and its rows are those without the node and without workers
-- (EXPLAIN by EXECUTE INTO: PostgreSQL plans no workers for the query of a cursor, which a FOR loop opens)
CREATE FUNCTION pg_check(q text, OUT node bool, OUT gather bool, OUT same bool) LANGUAGE plpgsql AS $$
DECLARE j jsonb; workers int := current_setting('max_parallel_workers_per_gather')::int;
BEGIN
	EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) ' || q INTO j;
	node := jsonb_path_exists(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
	gather := jsonb_path_exists(j, '$.** ? (@."Node Type" == "Gather" || @."Node Type" == "Gather Merge")');
	same := pg_rows(q, true, workers) = pg_rows(q, false, 0) AND pg_rows(q, true, workers) = pg_rows(q, true, 0);
END $$;

CREATE TABLE pg_q (n int, label text, q text);
INSERT INTO pg_q VALUES
	(1, 'one entity, text qual off the keys', $q$SELECT tag, count(*), sum(v) FROM pg_facts WHERE eid = 42 AND note LIKE 'n4%' GROUP BY tag$q$),
	(2, 'one entity, text qual on the key', $q$SELECT tag, count(*), sum(v) FROM pg_facts WHERE eid = 42 AND tag LIKE 't1%' GROUP BY tag$q$),
	(3, 'a date range, text qual off the keys', $q$SELECT tag, count(*) FROM pg_facts WHERE eid BETWEEN 10 AND 12 AND note LIKE '%7' GROUP BY tag$q$),
	(4, 'every granule, text qual off the keys', $q$SELECT tag, count(*), sum(v) FROM pg_facts WHERE note LIKE 'n4%' GROUP BY tag$q$);
SELECT n, label, c.* FROM pg_q, LATERAL pg_check(q) c ORDER BY n;

-- a LATERAL generate_series of the row, alone, after a qual, with a lookup table and LEFT, on a sift_col index and on a sift_table: under a Gather when it is forced
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET sift.test_agg_par_min_rows = 0;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 3;
CREATE TABLE pg_ser (id int, n int, k int, b bigint, v float8) WITH (autovacuum_enabled = false);
INSERT INTO pg_ser SELECT g, CASE WHEN g % 11 = 0 THEN NULL ELSE g % 6 - 2 END, g % 7, CASE WHEN g % 13 = 0 THEN NULL ELSE (g % 4) * 3000000000 END, g * 0.5 FROM generate_series(1, 50000) g;
CREATE INDEX pg_ser_col ON pg_ser USING sift_col (id, n, k, b, v);
CREATE TABLE pg_ser_t (id int, n int, k int, v float8) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO pg_ser_t SELECT id, n, k, v FROM pg_ser;
CREATE TABLE pg_kinds (id int PRIMARY KEY, label text);
INSERT INTO pg_kinds SELECT g, 'kind ' || g FROM generate_series(0, 6) g;
VACUUM (FREEZE, ANALYZE) pg_ser, pg_ser_t, pg_kinds;
TRUNCATE pg_q;
INSERT INTO pg_q VALUES
	(1, 'series of two columns', $q$SELECT g, count(*), sum(s.v) FROM pg_ser s CROSS JOIN LATERAL generate_series(s.n, s.k) g GROUP BY 1$q$),
	(2, 'series of int8 with a step', $q$SELECT g, count(*) FROM pg_ser s CROSS JOIN LATERAL generate_series(s.b, s.b + s.k * 1000000000::bigint, 1000000000) g GROUP BY 1$q$),
	(3, 'series after a qual', $q$SELECT s.k, g, count(*) FROM pg_ser s CROSS JOIN LATERAL generate_series(1, s.n) g WHERE s.id % 3 = 0 GROUP BY 1, 2$q$),
	(4, 'LEFT series', $q$SELECT g, count(s.id) FROM pg_ser s LEFT JOIN LATERAL generate_series(1, s.n) g ON true GROUP BY 1$q$),
	(5, 'series and a lookup table', $q$SELECT d.label, count(*), sum(g) FROM pg_ser s JOIN pg_kinds d ON d.id = s.k CROSS JOIN LATERAL generate_series(0, s.n) g GROUP BY 1$q$),
	(6, 'series of a sift_table', $q$SELECT g, count(*), sum(t.v) FROM pg_ser_t t CROSS JOIN LATERAL generate_series(t.n, t.k) g GROUP BY 1$q$);
SELECT n, label, c.* FROM pg_q, LATERAL pg_check(q) c ORDER BY n;

-- ROLLUP and GROUPING SETS with a count(DISTINCT): the () set routes its plain and distinct records to one partition owner so all sets parallelize
CREATE TABLE pg_roll (a int, b int, c int, v int) WITH (autovacuum_enabled = false);
INSERT INTO pg_roll SELECT CASE WHEN i % 17 = 0 THEN NULL ELSE i % 7 END, i % 11, CASE WHEN i % 13 = 0 THEN NULL ELSE i % 5021 END, i FROM generate_series(1, 50000) i;
CREATE INDEX pg_roll_col ON pg_roll USING sift_col (a, b, c, v);
VACUUM (FREEZE, ANALYZE) pg_roll;
TRUNCATE pg_q;
INSERT INTO pg_q VALUES
	(1, 'ROLLUP', 'SELECT a, b, count(DISTINCT c), sum(v) FROM pg_roll GROUP BY ROLLUP (a, b)'),
	(2, 'a set of no keys', 'SELECT a, count(DISTINCT c) FROM pg_roll GROUP BY GROUPING SETS ((a), ())'),
	(3, 'the sets of keys only', 'SELECT a, b, count(DISTINCT c) FROM pg_roll GROUP BY GROUPING SETS ((a), (a, b))');
SELECT n, label, c.* FROM pg_q, LATERAL pg_check(q) c ORDER BY n;
EXPLAIN (COSTS OFF, VERBOSE) SELECT a, count(DISTINCT c) FROM pg_roll GROUP BY GROUPING SETS ((a), ());

-- the compute threads of the backend size their tables by work_mem * hash_mem_multiplier: 1 MB does not hold them, 64 times 1 MB holds them for every granule, as 64 MB does
SET parallel_setup_cost = 10000000;
SET parallel_tuple_cost = 10000000;
SET sift.test_agg_par_min_rows = 1000;
SET max_parallel_workers_per_gather = 2;
CREATE TABLE pg_th (id int, eid int, v float8) WITH (autovacuum_enabled = false);
-- why: the compute threads take a scan of 16 granules (SIFT_PAR_ITEMS_MIN) of 8192 rows or more
INSERT INTO pg_th SELECT i, (i * 37) % 300, i * 0.5 FROM generate_series(1, 200000) i;
CREATE INDEX pg_th_col ON pg_th USING sift_col (id, eid, v);
VACUUM (FREEZE, ANALYZE) pg_th;
CREATE FUNCTION pg_threads(OUT planned bool, OUT all_folded bool, OUT same bool) LANGUAGE plpgsql AS $$
DECLARE j jsonb; q text := 'SELECT eid, count(*), sum(v) FROM pg_th GROUP BY eid';
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO j;
	planned := j #>> '{0,Plan,Parallel Restriction}' = 'the threads of the backend share its scan';
	all_folded := j #> '{0,Plan,Sift,Granules,Folded By Threads}' = j #> '{0,Plan,Sift,Granules,Scanned}';
	same := pg_rows(q, true, 2) = pg_rows(q, false, 0);
END $$;
SET work_mem = '1MB';
SET hash_mem_multiplier = 1;
SELECT current_setting('work_mem') AS work_mem, current_setting('hash_mem_multiplier') AS hash_mem_multiplier, * FROM pg_threads();
SET hash_mem_multiplier = 64;
SELECT current_setting('work_mem') AS work_mem, current_setting('hash_mem_multiplier') AS hash_mem_multiplier, * FROM pg_threads();
SET work_mem = '64MB';
SET hash_mem_multiplier = 1;
SELECT current_setting('work_mem') AS work_mem, current_setting('hash_mem_multiplier') AS hash_mem_multiplier, * FROM pg_threads();
RESET work_mem;
RESET hash_mem_multiplier;

DROP FUNCTION pg_check(text), pg_rows(text, bool, int), pg_threads();
DROP TABLE pg_q, pg_facts, pg_ser, pg_ser_t, pg_kinds, pg_roll, pg_th;
