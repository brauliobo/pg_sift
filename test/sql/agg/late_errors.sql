-- An expression that fails on one late row fails the query with PostgreSQL's SQLSTATE in a filter, an aggregate, a map, an unnested array, a pre-aggregate, a two-level query and an ordered scan, and returns no row; a savepoint and the session go on after it
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/core/twins.sql
SET sift.test_limits = 'f2_granule_rows=256';
CREATE TABLE items (id int, k1 int, val int, tag text, doc jsonb, props jsonb);
INSERT INTO items SELECT i, i % 7, i - 1990, CASE WHEN i = 1990 THEN 'x' ELSE (i % 50)::text END, CASE WHEN i = 1990 THEN '{"a": 1}' ELSE jsonb_build_array(jsonb_build_object('a', i % 3, 'x', i - 1990)) END,
	jsonb_build_object('p1', i % 5, 'p2', CASE WHEN i = 1990 THEN 'x' ELSE '4' END) FROM generate_series(1, 2000) i;
SELECT twin_make('items', $$key_order = 'id', preagg = 'cube(k1)', paths = 'doc[]{a int4, x int4}, props.* float8'$$);
ANALYZE items;
CREATE TABLE dims (k1 int PRIMARY KEY, label text);
INSERT INTO dims SELECT i, 'd' || i % 3 FROM generate_series(0, 6) i;
ANALYZE dims;
CREATE TABLE cases (n int, q text);
INSERT INTO cases SELECT row_number() OVER (), q FROM unnest(ARRAY[
	'SELECT count(*) FROM items@ WHERE 10 / val > 1', 'SELECT k1, count(*) FROM items@ WHERE 10 / val > 1 GROUP BY k1', 'SELECT k1, sum(10 / val) FROM items@ GROUP BY k1', 'SELECT k1, count(*) FILTER (WHERE 10 / val > 1) FROM items@ GROUP BY k1',
	'SELECT sum(tag::int) FROM items@', 'SELECT tag::int, count(*) FROM items@ GROUP BY 1', 'SELECT k1, sum(CASE WHEN tag::int > 3 THEN 1 END) FROM items@ GROUP BY k1', 'SELECT sum(jsonb_array_length(doc)) FROM items@',
	'SELECT count(*) FROM items@ WHERE jsonb_array_length(doc) = 1', 'SELECT (e->>''a'')::int, count(*) FROM items@, jsonb_array_elements(doc) e GROUP BY 1', 'SELECT k1, sum((props->>''p2'')::int) FROM items@ GROUP BY k1',
	'SELECT m.key, sum(m.value::int) FROM items@, jsonb_each_text(props) m GROUP BY 1', 'SELECT d.label, sum(10 / i.val) FROM items@ i JOIN dims d USING (k1) GROUP BY 1', 'SELECT d.label, count(*) FROM items@ i JOIN dims d USING (k1) WHERE 10 / i.val >= 0 GROUP BY 1',
	'SELECT avg(s) FROM (SELECT k1, sum(10 / val) AS s FROM items@ GROUP BY k1) t', 'SELECT max(n) FROM (SELECT id / 10, count(*) FILTER (WHERE 10 / val > 0) AS n FROM items@ GROUP BY 1) t', 'SELECT id FROM items@ WHERE 10 / val > -100 ORDER BY id DESC LIMIT 3',
	'SELECT id, 10 / val FROM items@ ORDER BY 10 / val, id LIMIT 3', 'SELECT k1, count(*) FROM items@ GROUP BY k1 HAVING 10 / (k1 - 3) > 0', 'SELECT sum(val * 2147483) FROM items@ WHERE val < 0',
	'SELECT sum(10 / val) FROM items@ WHERE id < 1990', 'SELECT sum(10 / val) FROM items@ WHERE val <> 0', 'SELECT k1, sum(CASE WHEN val <> 0 THEN 10 / val END) FROM items@ GROUP BY k1', 'SELECT sum(tag::int) FROM items@ WHERE id < 1000']) q;
SELECT n, twin(q, true) FROM cases ORDER BY n;
SELECT twin_sift(true);
\set VERBOSITY sqlstate
BEGIN;
SAVEPOINT s;
SELECT k1, sum(10 / val) FROM items_f1 GROUP BY k1;
ROLLBACK TO s;
SELECT count(*), sum(val) FROM items_f1 WHERE k1 = 3;
SELECT d.label, sum(10 / i.val) FROM items_f2 i JOIN dims d USING (k1) GROUP BY 1;
ROLLBACK TO s;
SELECT count(*), sum(val) FROM items_f2 WHERE k1 = 3;
DECLARE c CURSOR FOR SELECT id FROM items_f2 WHERE 10 / val > -100;
FETCH 2 FROM c;
MOVE FORWARD ALL IN c;
ROLLBACK TO s;
SELECT k1, count(*) FROM items_f2 GROUP BY k1 ORDER BY k1 LIMIT 2;
COMMIT;
\set VERBOSITY default
SELECT twin_changed();
DROP TABLE items, items_f1, items_f2, dims, cases;
DROP FUNCTION twin_name(text, text), twin_run(text, text[]), twin_changed(text[]), twin(text, bool, text[]), twin_answer(text, bool), twin_make(text, text, text), twin_sift(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
