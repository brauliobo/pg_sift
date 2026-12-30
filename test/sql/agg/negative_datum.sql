-- A negative int2, int4, date or float4 value leaves a sift node as the same 64-bit word a heap scan gives, its sign extended: a node above that compares or hashes whole words (Memoize in binary mode) sees one value, not two
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/core/twins.sql
CREATE TABLE items (id int, k2 int2, k4 int4, day date, f4 real, val int);
INSERT INTO items SELECT i, i % 40 - 20, i % 40 - 20, date '2000-01-01' + (i % 40 - 20), (i % 40 - 20) / 4.0, i % 11 - 5 FROM generate_series(1, 4000) i;
SELECT twin_make('items', $$key_order = 'id'$$);
ANALYZE items;
-- word(v): the Datum of v, all 64 bits of it, read right above the node: a sort in between would build the value again
CREATE FUNCTION word(int2) RETURNS int8 LANGUAGE internal IMMUTABLE STRICT AS 'int8up';
CREATE FUNCTION word(int4) RETURNS int8 LANGUAGE internal IMMUTABLE STRICT AS 'int8up';
CREATE FUNCTION word(date) RETURNS int8 LANGUAGE internal IMMUTABLE STRICT AS 'int8up';
CREATE FUNCTION word(real) RETURNS int8 LANGUAGE internal IMMUTABLE STRICT AS 'int8up';
CREATE TABLE shapes (shape text, q text);
INSERT INTO shapes VALUES
	('group', 'SELECT %s FROM items@ GROUP BY 1'),
	('group, two keys', 'SELECT %1$s FROM items@ GROUP BY %1$s, val'),
	('group, top', 'SELECT %s FROM items@ GROUP BY 1 ORDER BY 1 LIMIT 7'),
	('group of a join', 'SELECT a.%s FROM items@ a JOIN items@ b ON a.id = b.id GROUP BY 1'),
	('grouping sets', 'SELECT %1$s FROM items@ GROUP BY GROUPING SETS ((%1$s), (%1$s, val))'),
	('distinct', 'SELECT DISTINCT %s FROM items@'),
	('distinct on', 'SELECT DISTINCT ON (val) %s FROM items@ ORDER BY val, id'),
	('min', 'SELECT min(%s) FROM items@'),
	('min by group', 'SELECT min(%s) FROM items@ GROUP BY val'),
	('min by ordered key', 'SELECT min(%s) FROM items@ GROUP BY id'),
	('percentile', 'SELECT percentile_disc(0.1) WITHIN GROUP (ORDER BY %s) FROM items@'),
	('mode', 'SELECT mode() WITHIN GROUP (ORDER BY %s) FROM items@ WHERE id < 20'),
	('top by value', 'SELECT %1$s FROM items@ ORDER BY %1$s LIMIT 9'),
	('top by another column', 'SELECT %s FROM items@ ORDER BY id LIMIT 30'),
	('lag', 'SELECT lag(%s) OVER (ORDER BY id) FROM items@'),
	('first value', 'SELECT first_value(%s) OVER (PARTITION BY val ORDER BY id) FROM items@'),
	('min of a window', 'SELECT min(%s) OVER (PARTITION BY val) FROM items@');
SELECT shape, k, twin(format('SELECT v, word(v) FROM (' || q || ' OFFSET 0) t(v) OFFSET 0', k), true) FROM shapes, unnest(ARRAY['k2', 'k4', 'day', 'f4']) k ORDER BY shape COLLATE "C", k COLLATE "C";
DROP TABLE items, items_f1, items_f2, shapes;
DROP FUNCTION word(int2), word(int4), word(date), word(real), twin_name(text, text), twin_run(text, text[]), twin_changed(text[]), twin(text, bool, text[]), twin_answer(text, bool), twin_make(text, text, text), twin_sift(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
