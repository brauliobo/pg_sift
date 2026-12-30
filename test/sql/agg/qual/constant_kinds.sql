-- A constant of every kind (int, float, numeric, text, enum, bool, date) in WHERE, in FILTER, in a pre-aggregated cube and over the elements of an array: the rows of the heap, in both formats
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=256';
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/core/twins.sql
CREATE TYPE tag_kind AS ENUM ('lo', 'ok', 'hi');
CREATE TABLE items (id int, k1 int, val float8, val4 float4, num numeric(8,2), tag text, kind tag_kind, flag bool, day date, doc jsonb);
INSERT INTO items SELECT i, i % 7, CASE WHEN i % 50 = 0 THEN NULL ELSE (i % 40) / 4.0 END, (i % 16) / 8.0, (i % 30) / 4.0, 't' || i % 5, (enum_range(NULL::tag_kind))[1 + i % 3],
	CASE WHEN i % 11 = 0 THEN NULL ELSE i % 2 = 0 END, DATE '2025-01-01' + i % 60,
	jsonb_build_array(jsonb_build_object('a', 'e' || i % 4, 'x', (i % 8) / 2.0, 'b', i % 3 = 0), jsonb_build_object('a', 'e' || i % 3, 'x', 1.5, 'b', i % 5 = 0))
FROM generate_series(1, 1500) i;
SELECT twin_make('items', $$key_order = 'id', preagg = 'cube(k1, tag, flag)', paths = 'doc[]{a text, x float8, b bool}'$$);
VACUUM items_f2;
ANALYZE items;
CREATE TABLE preds (n int, p text);
INSERT INTO preds SELECT row_number() OVER (), p FROM unnest(ARRAY[
	'val = 2.5', 'val <> 2.5', 'val > 7.25', 'val <= 0.5', 'val BETWEEN 1.25 AND 3', 'val = 2', 'val IN (0.25, 9.75, 100)', 'val IS NULL', 'val = ''NaN''',
	'val4 = 0.5::float4', 'val4 >= 1.5', 'num = 3.25', 'num > 7', 'num < 0.3',
	'tag = ''t3''', 'tag <> ''t3''', 'tag IN (''t0'', ''t4'', ''zz'')', 'tag = ''2.5''', 'tag LIKE ''t%''',
	'kind = ''ok''', 'kind > ''lo''', 'kind IN (''lo'', ''hi'')',
	'flag', 'NOT flag', 'flag IS NOT TRUE', 'flag IS NULL', 'day = ''2025-01-31''', 'day >= ''2025-02-20''',
	'k1 = 3 AND val = 2.5', 'tag = ''t1'' AND flag', 'tag = ''t1'' AND val > 2.5 AND kind = ''hi''', 'k1 = 3 OR val = 2.5']) p;
SELECT p, twin(format('SELECT count(*), sum(k1), min(id), max(val) FROM items@ WHERE %s', p)) FROM preds ORDER BY n;
SELECT p, twin(format('SELECT k1, count(*) FILTER (WHERE %1$s), sum(val) FILTER (WHERE %1$s) FROM items@ GROUP BY k1', p), true) FROM preds ORDER BY n;
SELECT p, twin(format('SELECT tag, count(*), sum(k1) FROM items@ WHERE %s GROUP BY tag', p), true) FROM unnest(ARRAY['k1 = 3', 'flag', 'NOT flag AND k1 < 2', 'tag = ''t2''', 'tag IN (''t1'', ''t2'') AND flag']) p;
SELECT p, twin(format('SELECT e.a, count(*), sum(e.x) FROM items@ t, jsonb_to_recordset(t.doc) AS e(a text, x float8, b bool) WHERE %s GROUP BY e.a', p), true)
FROM unnest(ARRAY['e.x = 1.5', 'e.x > 1.5', 'e.x <> 0', 'e.a = ''e1''', 'e.a <> ''e1''', 'e.b', 'NOT e.b', 'e.a = ''e2'' AND e.x = 1.5', 'e.x = 1.5 AND t.val = 2.5', 'e.x = 1.5 AND t.tag = ''t1''', 'e.x IN (0.5, 3.5)']) p;
DROP TABLE items, items_f1, items_f2, preds;
DROP TYPE tag_kind;
DROP FUNCTION twin_name(text, text), twin_run(text, text[]), twin_changed(text[]), twin(text, bool, text[]), twin_answer(text, bool), twin_make(text, text, text), twin_sift(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
