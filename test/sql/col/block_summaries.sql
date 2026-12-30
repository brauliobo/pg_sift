-- Blocks whose summary has a flag: one constant value, only NULL, NaN among numbers, a sum past bigint, and floats that change encoding inside a block. Values, sums and pruning, before and after a rebuild
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/core/twins.sql
SET sift.test_limits = 'f2_granule_rows=512';
CREATE TABLE items (id int, k1 int, same int, big int8, val float8, val4 float4, mix float8, tag text, gap int);
INSERT INTO items SELECT i, i / 500, 7 + i / 512, CASE WHEN i % 512 < 300 THEN 9223372036854775000 ELSE -i END, CASE WHEN i / 256 = 1 AND i % 5 = 0 THEN 'NaN'::float8 WHEN i / 256 = 2 THEN 'NaN' ELSE i / 4.0 END,
	CASE WHEN i % 700 = 3 THEN 'NaN' ELSE (i % 64)::float4 END, CASE WHEN i % 512 NOT BETWEEN 500 AND 509 THEN (i % 10) / 10.0 ELSE pi() * i END, CASE WHEN i / 256 = 3 THEN NULL ELSE 'c' || i / 256 END, CASE WHEN i % 1024 < 750 THEN NULL ELSE 5 END
FROM generate_series(0, 2047) i;
SELECT twin_make('items', $$key_order = 'id'$$);
ANALYZE items;
CREATE TABLE cases (n int, q text);
INSERT INTO cases SELECT row_number() OVER (), q FROM unnest(ARRAY[
	'SELECT k1, sum(same), min(same), max(same), count(same), sum(gap), count(gap), min(gap) FROM items@ GROUP BY k1', 'SELECT sum(big), min(big), max(big), avg(big) FROM items@',
	'SELECT k1, sum(big), max(big) FROM items@ GROUP BY k1', 'SELECT sum(val), min(val), max(val), count(val) FROM items@', 'SELECT k1, min(val), max(val), sum(val4), max(val4) FROM items@ GROUP BY k1',
	'SELECT count(*), sum(id) FROM items@ WHERE same = 8', 'SELECT count(*), sum(id) FROM items@ WHERE same > 9', 'SELECT count(*), sum(id) FROM items@ WHERE big > 0', 'SELECT count(*), sum(id) FROM items@ WHERE big < 0',
	'SELECT count(*), sum(id) FROM items@ WHERE val = ''NaN''', 'SELECT count(*), sum(id) FROM items@ WHERE val > 1000', 'SELECT count(*), sum(id) FROM items@ WHERE val < 10', 'SELECT count(*), sum(id) FROM items@ WHERE val4 >= 63', 'SELECT count(*), sum(id) FROM items@ WHERE val = 0', 'SELECT count(*), sum(id) FROM items@ WHERE val4 = 0', 'SELECT count(*), sum(id) FROM items@ WHERE val4 = ''NaN''', 'SELECT val4, count(*) FROM items@ GROUP BY val4', 'SELECT same, count(*), sum(big) FROM items@ GROUP BY same',
	'SELECT count(*), sum(id) FROM items@ WHERE gap = 5', 'SELECT count(*), sum(id) FROM items@ WHERE gap IS NULL', 'SELECT count(*), sum(id) FROM items@ WHERE tag = ''c1''', 'SELECT count(*), sum(id) FROM items@ WHERE tag IS NULL',
	'SELECT count(*), min(mix), max(mix), min(id) FROM items@ WHERE mix > 1', 'SELECT id, mix, val FROM items@ WHERE id BETWEEN 120 AND 135', 'SELECT md5(string_agg(mix::text || val::text || val4::text || big, '','' ORDER BY id)) FROM items@']) q;
SELECT n, twin(q, true) FROM cases ORDER BY n;
SELECT twin_run('DELETE FROM items@ WHERE id % 100 = 1');
VACUUM items_f1, items_f2;
SELECT twin_changed();
SELECT twin_run('DELETE FROM items@ WHERE id % 3 = 0');
SELECT twin_changed();
VACUUM items_f1, items_f2;
REINDEX TABLE items_f1;
REINDEX TABLE items_f2;
SELECT twin_changed();
SELECT i, sift.col_verify(i, true) FROM unnest(ARRAY['items_f1_col', 'items_f2_col']::regclass[]) i;
DROP TABLE items, items_f1, items_f2, cases;
DROP FUNCTION twin_name(text, text), twin_run(text, text[]), twin_changed(text[]), twin(text, bool, text[]), twin_answer(text, bool), twin_make(text, text, text), twin_sift(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
