-- Parallel workers give the serial answer in both formats, and an error raised in a worker reaches the session, which then goes on
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/core/twins.sql
SET sift.test_limits = 'f2_granule_rows=256,par_build_rows=1';
SET sift.test_agg_par_min_rows = 1;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET max_parallel_maintenance_workers = 2;
CREATE TABLE items (id int, k1 int, k2 int, val int, tag text, doc jsonb);
INSERT INTO items SELECT i, i % 11, i % 701, i % 90, 't' || i % 6, jsonb_build_array(jsonb_build_object('a', 'e' || i % 4, 'x', i % 9)) FROM generate_series(1, 3000) i;
SELECT twin_make('items', $$key_order = 'id', paths = 'doc[]{a text, x int4}'$$);
ANALYZE items;
CREATE TABLE cases (n int, sorted bool, q text);
INSERT INTO cases VALUES (1, true, 'SELECT k1, count(*), sum(val), min(id), max(tag) FROM items@ GROUP BY k1'), (2, true, 'SELECT count(*), sum(val), avg(val) FROM items@ WHERE k2 > 350'),
	(3, true, 'SELECT k2, count(DISTINCT val), sum(id) FROM items@ GROUP BY k2'), (4, false, 'SELECT id, val FROM items@ WHERE k1 = 3 ORDER BY val DESC, id LIMIT 20'),
	(5, true, 'SELECT e.a, sum(e.x), count(*) FROM items@ t, jsonb_to_recordset(t.doc) AS e(a text, x int) GROUP BY e.a'), (6, true, 'SELECT tag, count(*) FILTER (WHERE val > 45), sum(val) FROM items@ GROUP BY tag HAVING sum(val) > 10'),
	(7, true, 'SELECT k1, sum(100 / (val - 90)) FROM items@ GROUP BY k1'), (8, true, 'SELECT k1, sum(100 / (id - 2900)) FROM items@ GROUP BY k1'), (9, true, 'SELECT count(*) FROM items@ WHERE 10 / (id - 2900) > 3'), (10, true, 'SELECT count(*) FROM items@');
SET max_parallel_workers_per_gather = 2;
SET sift.test_par_workers = 2;
SELECT n, twin(q, sorted) FROM cases ORDER BY n;
SELECT sift_helpers.plan_text('SELECT k1, count(*), sum(val) FROM items_f' || f || ' GROUP BY k1', true) ~ 'Workers Launched: [12]' AS workers_ran FROM generate_series(1, 2) f;
DROP TABLE items, items_f1, items_f2, cases;
DROP FUNCTION twin_name(text, text), twin_run(text, text[]), twin_changed(text[]), twin(text, bool, text[]), twin_answer(text, bool), twin_make(text, text, text), twin_sift(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
