-- Boolean, 32-bit and other JSON values read beside plain columns, several in one query and more than once, with null, missing and empty lists: every column keeps its own value
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/core/twins.sql
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE items (id int, k1 int, val int8, doc jsonb, list jsonb);
INSERT INTO items SELECT i, i % 5, i * 10000000000, CASE WHEN i % 17 = 0 THEN NULL WHEN i % 19 = 0 THEN '{}' ELSE jsonb_build_object('b', i % 2 = 0, 'c', i % 3 = 0, 'n', i % 100 - 50, 'm', i * 7, 'f', i / 8.0, 's', 's' || i % 6) END,
	CASE i % 6 WHEN 0 THEN NULL WHEN 1 THEN '[]' WHEN 2 THEN 'null' WHEN 3 THEN '[{"b": true, "n": 3}]' WHEN 4 THEN '[{"b": null, "n": 2147483647}, {"n": -2147483648}]' ELSE jsonb_build_array(jsonb_build_object('b', false, 'n', i)) END FROM generate_series(1, 1024) i;
SELECT twin_make('items', $$key_order = 'id', paths = 'doc.b bool, doc.c bool, doc.n int4, doc.m int4, doc.f float8, doc.s text, list[]{b bool, n int4}'$$);
ANALYZE items;
CREATE TABLE dims (k int PRIMARY KEY, flag bool);
INSERT INTO dims SELECT i, i % 3 = 0 FROM generate_series(1, 40) i;
ANALYZE dims;
CREATE TABLE cases (n int, q text);
INSERT INTO cases SELECT row_number() OVER (), q FROM unnest(ARRAY[
	'SELECT (doc->>''b'')::bool, count(*), sum(val), min(id), max(id) FROM items@ GROUP BY 1', 'SELECT (doc->>''b'')::bool, (doc->>''c'')::bool, (doc->>''n'')::int, k1, sum(val), sum(id) FROM items@ GROUP BY 1, 2, 3, 4',
	'SELECT k1, sum((doc->>''n'')::int), sum((doc->>''m'')::int), sum((doc->>''f'')::float8), sum(val), max(id) FROM items@ GROUP BY k1', 'SELECT (doc->>''n'')::int, sum(val), count(*) FILTER (WHERE (doc->>''b'')::bool), sum((doc->>''m'')::int) FILTER (WHERE (doc->>''c'')::bool) FROM items@ GROUP BY 1',
	'SELECT id, (doc->>''b'')::bool, (doc->>''n'')::int, val, (doc->>''m'')::int, k1 FROM items@ ORDER BY id LIMIT 200', 'SELECT doc->>''s'', bool_or((doc->>''b'')::bool), bool_and((doc->>''c'')::bool), min((doc->>''n'')::int), sum(val) FROM items@ GROUP BY 1',
	'SELECT e.b, count(*), sum(e.n), sum(t.val), min(t.id) FROM items@ t, jsonb_to_recordset(CASE WHEN jsonb_typeof(t.list) = ''array'' THEN t.list END) AS e(b bool, n int) GROUP BY e.b', 'SELECT t.k1, e.b, sum(e.n), sum(t.val) FROM items@ t LEFT JOIN jsonb_to_recordset(CASE WHEN jsonb_typeof(t.list) = ''array'' THEN t.list END) AS e(b bool, n int) ON true GROUP BY 1, 2',
	'SELECT count(*), sum(val) FROM items@ WHERE (doc->>''b'')::bool AND (doc->>''n'')::int > 10', 'SELECT k1, count(*) FROM items@ WHERE NOT (doc->>''c'')::bool AND (doc->>''m'')::int % 2 = 0 GROUP BY 1', 'SELECT jsonb_typeof(list), count(*), sum(val) FROM items@ GROUP BY 1',
	'SELECT count(*), sum(jsonb_array_length(list)) FROM items@ WHERE jsonb_typeof(list) = ''array''', 'SELECT sum(val), bool_or((doc->>''b'')::bool) FROM items@ WHERE id < 0', 'SELECT (doc->>''b'')::bool, sum((doc->>''n'')::int), sum(val) FROM items@ WHERE id = 64 GROUP BY 1',
	'SELECT (doc->>''b'')::bool, sum((doc->>''n'')::int), sum(val) FROM items@ WHERE id BETWEEN 65 AND 128 GROUP BY 1',
	'SELECT id % 60 IN (SELECT k FROM dims WHERE flag), count(*), sum(val), sum(k1), max(id) FROM items@ GROUP BY 1', 'SELECT k1 IN (SELECT k FROM dims WHERE flag), id IN (SELECT k FROM dims), k1, sum(val), sum(id) FROM items@ GROUP BY 1, 2, 3',
	'SELECT k1, count(*) FILTER (WHERE id IN (SELECT k FROM dims WHERE flag)), sum(val), sum(id) FROM items@ GROUP BY 1', 'SELECT id, k1, id IN (SELECT k FROM dims WHERE flag), val FROM items@ ORDER BY id LIMIT 80',
	'SELECT width_bucket(k1, 0, 5, 3), width_bucket(id, 0, 1025, 4), sum(val), sum(id) FROM items@ GROUP BY 1, 2']) q;
SELECT n, twin(q, true) FROM cases ORDER BY n;
SELECT twin_run('DELETE FROM items@ WHERE id <> 77');
SELECT twin_changed();
SELECT twin_run('DELETE FROM items@');
SELECT twin_changed();
DROP TABLE items, items_f1, items_f2, dims, cases;
DROP FUNCTION twin_name(text, text), twin_run(text, text[]), twin_changed(text[]), twin(text, bool, text[]), twin_answer(text, bool), twin_make(text, text, text), twin_sift(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
